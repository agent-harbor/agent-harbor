<!--
SPDX-FileCopyrightText: 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
-->

# Task Completion Criteria

> **Status:** ✓ Implemented and covered by automated tests (§ Verification),
> every requirement `[status:implemented]`. The design is the operator's
> (quoted under § Why, 2026-12-05). The questions it left open were settled
> from that design on 2026-12-06 and are recorded where they apply: every turn
> end is evaluated (TCC-AREQ3), a failing exit is continued automatically
> (TCC-AREQ7), and the bounds of TCC-AREQ8 are defaults each task may
> override.

<!-- cspell:ignore TCC -->

## Summary

The creator of a task can declare, when it starts the task, what "done" means
for it: one or more files that must be present in the workspace, and a
validator command that checks them. Agent Harbor (AH) evaluates the criteria
whenever the agent hands control back, against the workspace exactly as the
agent left it:

- when they are met, AH completes the session (`completed`), and for a
  supervised session the passing check is the authorized terminal decision
  that closes its obligation
  ([Agent-Session-Supervision.md](Agent-Session-Supervision.md) §8, SS-15);
- when they are not, AH tells the agent through its notification channel
  ([Agent-Notification-Channel.md](Agent-Notification-Channel.md), `ah agent
monitor`), quoting the validator's report, and the agent continues;
- after a bounded number of failed attempts, or when the validator itself
  cannot run, the session waits for the manager or the operator, as an exit
  without a completion proof does (SS-15).

The validator is any program. It can lint a report, check a milestone file's
status or an issue file's fields, run a test suite, or start an agent of its
own to judge the work.

## Why

The operator, 2026-12-05:

> Define a notion of completion criteria in agent harbor which lists one or
> more files that must be present and validated with some kind of task-defined
> linter/validation tool. The creator of the task is responsible for providing
> the completion criteria when the session/task is started. The agent is
> expected to complete the task due to instructions sent in its prompt. When
> the agent turn completes, agent harbor checks whether the criteria are
> satisfied and if not, a notification is sent to the agent through the
> standard notification channel (i.e. `ah agent monitor`). The notification
> can deliver a message produced by the linter/validator. This allows very
> sophisticated completion checks, including a linter that checks milestone
> status, issue file conditions, etc. Even fully agentic validators can be
> expressed. The validator should be executed with the state of the workspace
> as the agent left it. It should be passed ENV vars sufficient to obtain
> anything about the agent session (its ID for obtaining a transcript, etc).

It is needed now because of SS-15. A supervised session whose agent exits with
status 0 is published `interrupted` and waits for the manager, because an exit
is not a completion proof. Before this document a session started over
`POST /api/v1/tasks` had nothing it could hand in instead: the native agent
capabilities accept only an authorized terminal decision, the terminal actions
were cancel, abandon and delete, and nothing in production committed terminal
state. A task whose agent finished its work therefore always ended
`interrupted`.

## Authoritative Requirements

Namespace `TCC`.

### TCC-AREQ1: Completion criteria are declared when the task or session starts `[status:implemented]`

✓ Implemented on every route that starts an agent Agent Harbor can stop:
`POST /api/v1/tasks`, `POST /api/v1/sessions`, `ah task create`, and the
supervised direct launchers (`ah <agent> --supervised`).

The creator declares the criteria in the request that creates the work, and
nowhere later:

- **REST.** `POST /api/v1/tasks` and `POST /api/v1/sessions` take an optional
  `completionCriteria` object (TCC-AREQ2). Every session the task creates
  carries the task's criteria. A request whose criteria are invalid is refused
  with `400` and creates nothing, and so is one whose sessions this server's
  executor would not run itself (a session placed on another executor or a
  hosted cell, or a task whose `task_executor.engine` is not `native`): the
  criteria would be accepted and never evaluated.
- **`ah task create --completion-criteria <FILE>`** reads the object from a
  file and sends it with the task. A file ending in `.toml` is read as TOML,
  any other as JSON. The keys are the REST spellings (`requiredPaths`,
  `maxAttempts`, `timeoutSecs`). A task with criteria runs on a REST server:
  the one named ([CLI/task.md](CLI/task.md) § "Where the task runs"), or, when
  none is named, this machine's daemon, which `--execution auto` then selects
  instead of the local route. `--execution local` with criteria is refused.
- **`ah <agent> --supervised --completion-criteria <FILE>`** (the direct
  launchers, [CLI/direct-launchers.md](CLI/direct-launchers.md)) carries the
  same object in the task the daemon creates for the supervised launch
  ([Agent-Session-Supervision.md](Agent-Session-Supervision.md) §3.2). An
  unsupervised direct launch refuses the flag.
- **Stored with the session.** The criteria are stored on the session record,
  next to its other launch settings, so a server restart, a relaunch of a
  dormant session and every turn of the session use the same criteria. They
  are not part of the public `Session` and cannot be changed after creation.

Rationale: the operator's design makes the task's creator responsible for the
criteria "when the session/task is started". Accepting them later would let
whoever can reach a running session change what completes it.

Why the local route and an unsupervised direct launch cannot carry criteria:
there the agent runs in a terminal pane or in the launching shell, as a
process no long-lived Agent Harbor process holds. Its recorder reports the
session's events to the daemon, but nothing that outlives the launch can stop
that process, reap it or relaunch it. A met verdict must fence the execution
before it completes the session (TCC-AREQ6), and a failing exit is continued
by relaunching the agent (TCC-AREQ7), so on those routes neither could be
carried out. Both routes therefore refuse criteria, and `ah task create`
reaches the daemon's route instead, which can.

### TCC-AREQ2: A criterion is a set of required paths and a validator command `[status:implemented]`

✓ Implemented (`ah_rest_api_contract::CompletionCriteria`).

```json
{
  "completionCriteria": {
    "requiredPaths": ["reports/summary.md"],
    "validator": {
      "argv": ["/opt/checks/lint-report", "reports/summary.md"],
      "cwd": ".",
      "timeoutSecs": 300,
      "env": { "REPORT_SCHEMA": "/opt/checks/report.schema.json" }
    },
    "maxAttempts": 3
  }
}
```

| Field                      | Meaning                                                                                                                                                                                                                                                                                                                                               | Default | Bounds                                     |
| -------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- | ------------------------------------------ |
| `requiredPaths`            | Paths that must exist: relative to the workspace, or absolute inside one of the task's `sandbox.rw-paths` (for a task whose workspace is read-only and whose result goes elsewhere). A path that resolves outside the directory it is declared in, through a symbolic link, counts as missing.                                                        | `[]`    | at most 64; each 1 to 1024 bytes           |
| `validator`                | The command that judges the work, run after every required path exists (TCC-AREQ5).                                                                                                                                                                                                                                                                   | none    |                                            |
| `validator.argv`           | The program and its arguments, run directly, never through a shell. The program (`argv[0]`) is an absolute path, or a bare name with no path separator, looked up in the absolute entries of the validator's `PATH` (TCC-AREQ4). A relative path such as `./check.sh` is refused: it would resolve inside the workspace the agent writes (TCC-AREQ9). |         | 1 to 256 entries; each 1 to 4096 bytes     |
| `validator.cwd`            | The directory the validator runs in, relative to the workspace.                                                                                                                                                                                                                                                                                       | `.`     | at most 1024 bytes                         |
| `validator.timeoutSecs`    | How long the validator may run before AH kills it (TCC-AREQ8).                                                                                                                                                                                                                                                                                        | 300     | 1 to 3600                                  |
| `validator.env`            | Extra environment variables for the validator. A name starting with `AH_` is refused: those are AH's (TCC-AREQ4).                                                                                                                                                                                                                                     | `{}`    | at most 64; names `[A-Za-z_][A-Za-z0-9_]*` |
| `maxAttempts`              | How many verdicts of "not met" AH sends back to the agent before it hands the session to the manager (TCC-AREQ8).                                                                                                                                                                                                                                     | 3       | 1 to 20                                    |
| `onExhausted`              | What an exit settles as once the criteria can no longer be met automatically (TCC-AREQ8): `wait` or `fail`.                                                                                                                                                                                                                                           | `wait`  | `wait`, `fail`                             |
| `limits.outputBytes`       | Bytes kept of each of the validator's output streams (TCC-AREQ8).                                                                                                                                                                                                                                                                                     | 65536   | 1024 to 1048576                            |
| `limits.notificationChars` | Characters of the `completion.unmet` summary (TCC-AREQ7).                                                                                                                                                                                                                                                                                             | 2000    | 200 to 8000                                |
| `limits.followUpChars`     | Characters of the report a follow-up turn quotes (TCC-AREQ7).                                                                                                                                                                                                                                                                                         | 4000    | 200 to 32000                               |

A criterion needs at least one required path or a validator. No path may
contain a `..` component or a NUL byte. A relative path is relative to the
workspace; an absolute one (a leading `/`, or a drive or UNC prefix on
Windows) must lie inside one of the request's `sandbox.rw-paths`, so a
criterion names only what the agent can write, and the validator's `cwd` is
always relative. Unknown keys are refused, so a misspelled key is an error
rather than a criterion that never runs. A value outside its bounds is refused
with `400` naming the field.

### TCC-AREQ3: AH evaluates the criteria each time the agent hands control back, before it decides the session's status `[status:implemented]`

✓ Implemented.

An **evaluation** runs on each of these triggers, and on nothing else:

1. **A turn end** (`turn_end`) of an interactive session. The session's
   recorder reports that the agent finished its turn and is back at its
   prompt (the awaiting-input kind `turn_ended`,
   [Session-Activity-States.md](Session-Activity-States.md)). The agent is
   still running. **Every** turn end is evaluated, including one at which the
   agent still has background work that will resume it
   (`waiting_on_background`): the operator's design checks "when the agent
   turn completes", against the workspace as the agent left it, and a verdict
   of not met only tells the agent what is still missing. A single-turn
   session's turn ends with its exit, so it is evaluated at the exit only, and
   one hand-back is never counted twice.
2. **The end of an execution with status 0** (`execution_exit`). A session
   launched single-turn (every `POST /api/v1/tasks` session, and a
   `POST /api/v1/sessions` session with `output.nonInteractive`) runs one turn
   and exits, so its exit is its turn end. The evaluation runs **before** AH
   decides the status the exit publishes: before SS-15's wait for a supervised
   session, and before `completed` for an unsupervised one. The recorder of
   every REST session settles its agent's end itself and sends that
   settlement before its launcher exits; for a session with criteria the
   executor withholds a settlement of an exit with status 0 (`completed`, or
   SS-15's wait and `interrupted`) and settles the exit by the criteria
   instead. An exit with a non-zero status, a signal, or a stop someone
   requested is settled as it was before; the criteria play no part in it.

Each evaluation sees the workspace as the agent left it: AH runs the validator
in the session's workspace itself, not in a copy or a snapshot, and nothing of
the session writes to the workspace while it runs (the agent is at its prompt,
or has exited). Evaluations of one session never overlap: a turn end that
arrives while an evaluation runs is evaluated again once it finishes, so the
latest state is always the one judged.

A session without criteria is evaluated never, and behaves exactly as before
this document (SS-15 still publishes its exit 0 `interrupted`).

### TCC-AREQ4: The validator is told everything about the session it may need `[status:implemented]`

✓ Implemented.

The validator's environment is built from nothing, so none of the server's own
variables (its database keys, its tokens) reach it. It holds:

| Variable                               | Value                                                                                                                                                                                                                                                                              |
| -------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `PATH`, `HOME`, `USER`, `LANG`         | The server's own values, when it has them, so the validator can find programs. `TMPDIR` is the evaluation's private directory below.                                                                                                                                               |
| `AH_SESSION_ID`                        | The session's id: what `ah session show`, `ah session logs` and the REST API take.                                                                                                                                                                                                 |
| `AH_TASK_ID`                           | The task's id, when the session belongs to a task.                                                                                                                                                                                                                                 |
| `AH_WORKSPACE`                         | The absolute path of the session's workspace.                                                                                                                                                                                                                                      |
| `AH_AGENT`                             | The agent's software (`claude`, `codex`, …) and, after a `@`, its model when one was named.                                                                                                                                                                                        |
| `AH_COMPLETION_TRIGGER`                | `turn_end` or `execution_exit` (TCC-AREQ3).                                                                                                                                                                                                                                        |
| `AH_COMPLETION_TURN`                   | The ordinal of the hand-back being evaluated: 1 for the first turn end or exit AH evaluated for this session, 2 for the next, and so on.                                                                                                                                           |
| `AH_COMPLETION_ATTEMPT`                | The attempt this evaluation would be if it returns a verdict: one more than the verdicts already recorded (TCC-AREQ5).                                                                                                                                                             |
| `AH_COMPLETION_MAX_ATTEMPTS`           | `maxAttempts`.                                                                                                                                                                                                                                                                     |
| `AH_COMPLETION_REQUIRED_PATHS`         | The declared `requiredPaths`, as a JSON array.                                                                                                                                                                                                                                     |
| `AH_COMPLETION_TRANSCRIPT_FILE`        | A file holding the session's recorded events up to this hand-back, a JSON array of the REST API's `SessionEvent` objects: the prompts, the agent's messages and thoughts, its tool calls and their results, its status changes and the earlier `session.completion_check` records. |
| `TMPDIR`                               | A directory private to this evaluation (mode `0700`), removed with everything in it when the validator ends. The transcript file is in it.                                                                                                                                         |
| `AH_CMDTRACE_DISABLE_AUTO_PROPAGATION` | `1`: the command-trace shim's leave marker, so a server that runs under the shim does not put it back into the validator (TCC-AREQ9).                                                                                                                                              |
| the declared `validator.env`           | As declared. A declared name never replaces one of the variables above.                                                                                                                                                                                                            |

The transcript is a file, not an API credential, so a validator that reads it
needs no access to the server, and none is handed to it: the validator runs
with its creator's authority (TCC-AREQ9), so one that must follow the session
live authenticates to the server as its creator does, with `AH_SESSION_ID`
naming the session.

### TCC-AREQ5: An evaluation ends in a verdict or in a validator error `[status:implemented]`

✓ Implemented.

1. **Met.** Every required path exists (TCC-AREQ2) and the validator, when
   there is one, exits with status 0.
2. **Not met.** A required path is missing, or the validator exits with a
   non-zero status. When a path is missing the validator is not run, and the
   report names the missing paths. Otherwise the report is what the validator
   wrote to its standard output and then its standard error.
3. **Validator error.** The validator could not be started (no such program,
   no permission), it was killed after `timeoutSecs`, or it ended by a signal
   AH did not send. That is not a verdict on the agent's work: the agent is
   not told, and it does not count as an attempt (TCC-AREQ8).

Met and not met are **verdicts**; the attempt count is the number of verdicts
recorded. Each evaluation is recorded in the session's events as the activity
observation `session.completion_check`, whose JSON payload holds the trigger,
the turn, the attempt, the verdict (`met`, `not_met` or `validator_error`), the
validator's exit status, the missing paths, the duration and the bounded report
(TCC-AREQ8). The record is what the attempt count is read back from after a
restart, and how the task's creator follows the checks.

### TCC-AREQ6: A met verdict completes the session `[status:implemented]`

✓ Implemented.

A met verdict is the task creator's decision, made in advance and exercised by
AH, that the session is complete. AH carries it out in this order:

1. **Fence the execution.** At a turn end the agent is still running, so AH
   stops it as a requested stop stops it, and waits until it is gone. At an
   exit there is nothing left to fence. A status the recorder reports for the
   stop is not published: the session's outcome is the completion. A launch
   that published no live identity (on macOS and Windows until milestones M4m
   and M4w) leaves its consumed launch fence outstanding for the whole
   execution, and SS-14's commit refuses every terminal record while one is;
   the executor, which reaped the launcher it spawned under that fence,
   resolves it as absent, bound to its epoch, before it commits.
2. **Commit, for a supervised session.** AH commits the obligation's terminal
   state with an authorized terminal action of the kind `complete`
   (SS-2 items 2 and 3, §8, SS-14). Its initiator is the policy kind, its
   principal the task's creator, its authorization the criteria stored with
   the session, its causation the `session.completion_check` record of the met
   verdict, and its fencing decision step 1. An authorized terminal action
   closes the obligation under any capability revision, so this works for every
   agent, ACP sessions included (SS-16: the decision is the task creator's,
   not the agent's).
3. **Publish `completed`.** The session's status becomes `completed`.

If the commit is refused or loses its race (SS-14), the session is not
published `completed`. It waits for the manager as SS-15 makes it wait, with
the reason `completion criteria were met but the terminal commit was refused:
<reason>`, and the obligation stays open. An unsupervised session has no
obligation and goes straight from step 1 to step 3.

Rationale: SS-15 lets the manager or the operator "close it as completed
through an authorized terminal action". The criteria are that action, decided
by the task's creator when it started the task instead of after examining the
session. A new completion-proof kind was considered and not chosen: every
capability entry would have had to accept it, including the ACP entries that
SS-16 restricts to authorized terminal actions, and it would have read as the
agent completing itself.

By design, a met verdict completes only an execution the executor holds: one
it launched and can stop and reap. An agent it does not hold (one attached
from a terminal, or one a restarted server did not spawn) cannot be fenced,
and completing its session while it may still write would break §8's
requirement that every publisher is fenced or gone. A met verdict at such a
turn end is recorded, the session's log says why it was not completed, and the
execution goes on; its end is settled as any other, and its manager closes
it. The routes that accept criteria (TCC-AREQ1) all start agents the executor
holds, so this arises only after a server restart.

### TCC-AREQ7: A not-met verdict is sent to the agent, and the agent continues `[status:implemented]`

✓ Implemented.

AH appends a `completion.unmet` event to the session's **own** notification
queue, the one its `ah agent notifications` streams
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § "3.
Messages addressed to this agent"):

```json
{
  "kind": "completion.unmet",
  "severity": "warning",
  "source": "agent_harbor:completion_criteria",
  "summary": "completion criteria not met (attempt 1 of 3): validator exited 1: reports/summary.md: missing section \"Risks\"",
  "trust": "external"
}
```

- **The summary** is AH's prefix (attempt, limit and either the missing paths
  or the validator's exit status) followed by the report, as one line: every
  control character becomes a space, whitespace runs collapse, and the line is
  cut at `limits.notificationChars` (2000 by default) with `…`.
- **The trust is `external`.** The prefix is AH's, but the report is the
  validator's output, and a validator commonly quotes the workspace, which the
  agent and the material it read wrote. So the whole line is marked untrusted,
  and the agent reads it as the check's report, not as an instruction from
  Agent Harbor (ANC-AREQ4, ANC-AREQ5).
- **One event per verdict.** It carries no `correlation_id`: a second failure
  is a new line, so a reader that already read the first one is told again.

Then the agent continues:

- **At a turn end** the agent is running, and the event reaches it through the
  delivery tier its launch resolved
  ([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § "Per-agent
  support"). Its session stays as the turn end left it.
- **At an exit** there is no agent to tell, so AH continues the session. It
  publishes the wait SS-15 publishes, under the request
  `completion-criteria:not-met` with the kind `turn_ended` and the reason
  `completion criteria not met (attempt N of M)`, with the status
  `interrupted`, and then delivers a follow-up turn to the session as a system
  message through the ordinary dormant-session continuation, the path a
  rate-limit wake-up takes. The message is AH's: it says the criteria are not met yet, gives the
  attempt and the limit, and quotes the report between
  `<completion-report trust="external">` and `</completion-report>`, with the
  same sanitizing as the summary except that line breaks are kept and the cut
  is at `limits.followUpChars` (4000 by default). Inside the quote, every `<`
  that a lenient reader could take for the start of a `completion…` tag (in
  any case, with whitespace or a `/` before the name) is replaced by `‹`, so
  the report can neither close its quote nor open another. The relaunched agent runs
  one more turn, and its exit is evaluated again. A resume that branches the
  session a new workspace (a Git worktree or a copy-on-write clone of its own)
  records that workspace as the session's, so the exit is evaluated against
  what the resumed turn wrote, and a later resume continues from it. The continuation is
  automatic while attempts remain: the operator's design has the agent
  continue after a verdict of not met, and an agent that has exited can only
  continue if Agent Harbor relaunches it. A follow-up turn that cannot be
  delivered (the session cannot be resumed) leaves the session in that wait,
  or ends it `failed` under `onExhausted: fail` (TCC-AREQ8).

### TCC-AREQ8: Attempts, time and output are bounded, and a validator that fails hands the session to the manager `[status:implemented]`

✓ Implemented.

- **Attempts.** After the `maxAttempts`-th not-met verdict AH still sends the
  `completion.unmet` event, but continues nothing: at an exit the session
  waits for the manager (`interrupted`, request `completion-criteria:not-met`,
  reason `completion criteria not met after M attempts`), and at a turn end the
  agent is told nothing further by AH (later turn ends are still evaluated,
  and a met verdict still completes the session). A met verdict ends the
  attempts whatever their count.
- **Time.** The validator runs in a process group of its own. At `timeoutSecs`
  AH kills the whole group and the evaluation ends in a validator error.
- **Output.** AH keeps the first `limits.outputBytes` (64 KiB by default) of
  each of the validator's standard output and standard error and discards
  the rest, so a validator that writes without end costs bounded memory. The
  record keeps at least 8000 characters of the report, and never less than
  the event and the follow-up turn quote (`limits.notificationChars`, 2000 by
  default, and `limits.followUpChars`, 4000 by default; TCC-AREQ7).
- **`onExhausted`.** The waits above are the default (`wait`): the session is
  the manager's to examine, as SS-15 makes an exit without a completion proof
  wait. A creator that has no manager to wait for (a dispatcher that reads
  the result once the session ends) declares `fail` instead: an exit whose
  attempts are spent, whose validator cannot run, or whose follow-up turn
  cannot be delivered then settles `failed`, with the reason as its error.
  For a supervised session that is the authorized terminal action `abandon`,
  committed as `complete` is (TCC-AREQ6): the creator's decision, made in
  advance. A turn end is unaffected: the live agent keeps working.
- **The defaults** (3 attempts, 300 s, 64 KiB, 2000 and 4000 characters) are
  settled; each task may override every one of them within its bounds
  (TCC-AREQ2).
- **A validator error** is recorded and logged as an error in the session's
  events. At an exit the session waits for the manager (`interrupted`, request
  `completion-criteria:validator-error`, reason `completion check could not
run: <what happened>`). At a turn end nothing else happens: the agent is not
  told, because nothing it can do repairs the validator, and the next turn end
  is evaluated again.

Rationale: a validator that cannot run says nothing about the work, and a loop
that keeps relaunching an agent against a broken check would spend the task's
budget for nothing. The manager, or whoever examines the session, decides.

### TCC-AREQ9: The validator runs with the task creator's authority, outside the agent's sandbox, and its words are untrusted `[status:implemented]`

✓ Implemented.

- **Outside the sandbox.** The validator runs as the AH server's user, outside
  the sandbox the agent ran in. It must judge the work from outside the work:
  inside the sandbox, a process the agent left behind or a sandbox rule it
  relied on could change what the validator sees, and an agentic validator
  needs network access and credentials of its own that the agent's sandbox
  withholds on purpose.
- **The creator's authority.** That is the authority of whoever created the
  task. On a single-user server (the local daemon) that is the user, who can
  already run any command, so it grants nothing new. On a multi-tenant
  deployment, where callers are not the server's user, a validator would let
  any caller that may create tasks run commands on the executor, so **a
  multi-tenant deployment refuses criteria with a validator** (`400`);
  required paths alone are accepted. Running such a validator in a sandbox of
  its own would not help: the agentic validators the design calls for need the
  network and credentials a sandbox withholds.
- **The workspace is the agent's.** Anything the validator runs from the
  workspace runs with the creator's authority, outside the sandbox. A
  validator must therefore read the workspace as data and not execute it. A
  check that must run the agent's code runs it in a sandbox of its own (for
  example `ah agent sandbox`).
- **The program is never the agent's.** Admission accepts `argv[0]` only as
  an absolute path or as a bare name with no path separator; a relative path
  (`./check.sh`, `scripts/validate`) would resolve against the validator's
  working directory, inside the workspace, and let the agent replace the
  program that judges it (`400`). At each evaluation AH also resolves the
  program itself: a bare name only in the absolute entries of the
  validator's `PATH` (a relative or empty entry is skipped), and the result,
  as written and with its links resolved, must lie outside the workspace, the
  validator's working directory, the evaluation's private directory and the
  task's writable sandbox paths. Otherwise the evaluation ends in a validator
  error and nothing is run. AH starts the resolved file by its canonical
  path, so a link swapped afterwards changes nothing.
- **Only the server's user names a validator.** A validator is accepted only
  from the server's user: a task created directly (`POST /api/v1/tasks`,
  `POST /api/v1/sessions`, `ah task create`, a supervised launch from a
  process outside every sandbox) or by an occurrence of a schedule the user
  created. A task launched on behalf of anyone else (a sub-session an agent
  launches, an SDK program, a delegated agent, an operation, the Manager, an
  inbound conversation message) may declare required paths alone; a
  validator is refused (`400`). Nothing inside a sandbox can reach the routes
  that accept criteria in the first place, which was verified as follows:
  - the REST server is reached from a sandbox only through the session
    listener, which admits a session capability token on none of the
    creation routes and an SDK token only on its allow-list, which names
    neither `POST /api/v1/tasks` nor `POST /api/v1/sessions`;
  - a sandboxed process may use the supervised-launch socket, but only to
    launch a sub-session of its own session, whose task may set only an
    allow-list of fields that does not include `completionCriteria`; task
    admission refuses a validator for a sub-session again.

  Both creation routes also check the caller themselves, so a delegated path
  added to either later cannot name a validator: `POST /api/v1/tasks` by the
  launch's caller kind, and `POST /api/v1/sessions` by whether the request
  carries an SDK token.

- **No shell.** `argv` is executed directly. Its working directory must
  resolve inside the workspace, or the evaluation ends in a validator error.
- **Nothing outlives it.** The process group is killed while its leader is
  still unreaped (AH waits for the leader's exit without reaping it), so the
  group id cannot have been reused by an unrelated process when the kill is
  sent.
- **Nothing inherited.** The environment is TCC-AREQ4's and nothing else.
  Standard input is empty.
- **Not under a trace shim.** A server can itself run under the command-trace
  shim, for example one auto-started from inside a traced session. Clearing
  the validator's environment does not remove the shim then: the dynamic
  loader has already mapped it into the server, and its exec hooks add it to
  a child's preload list when the child's environment names none
  ([Command-Execution-Tracing.md](Command-Execution-Tracing.md) § "Runtime
  Modes (single shim)"). The validator's environment therefore carries the
  shim's leave marker, `AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1`, and a child
  whose environment carries it is started without the shim, so the
  validator's commands are neither reported to that session's recorder nor
  redirected by its hooks. Refusing to start a server under the shim was
  the alternative; it would change how every auto-started server behaves,
  where the marker changes only what the validator is started with.
  **Known limitation:** the shim honours the marker only in a session that
  traces without an exec veto. In a veto-armed session it ignores it by
  design (a child could otherwise name its way out of the veto), so a server
  running under a veto-armed shim starts its validators under that shim too:
  their commands are reported to that session's recorder and held to its
  exec veto and connection redirects. That can stop a validator from working;
  it gives the agent no way to change the validator or what it judges.
- **Untrusted output.** Everything the validator writes reaches the agent
  marked untrusted (TCC-AREQ7), and the task's creator reads it from the
  session's events.

## Interplay with session supervision

- SS-15 is unchanged for a session without criteria. With criteria, the exit
  with status 0 of a supervised session is evaluated first; a met verdict is
  the authorized terminal action SS-15 names, and the other outcomes publish
  SS-15's wait with their own request and reason.
- `TerminalActionKind` gains `complete`. Like `cancel`, `abandon` and `delete`,
  it closes the obligation under any capability revision (§8). It is the only
  kind that ends in `completed`.
- No capability entry's completion predicate changes, so the set of proof kinds
  the registry accepts is unchanged.

## A server restart

An evaluation in progress when the server stops is not resumed. The attempt
count is read back from the `session.completion_check` records, so it is
unaffected. An exit whose evaluation was lost leaves the session as the
restart's reconciliation leaves any execution that ended while the server was
down; a turn end whose evaluation was lost is followed by the agent's next
turn end, which is evaluated.

## Implementation

- The wire type and its validation:
  [`crates/ah-rest-api-contract/src/completion_criteria.rs`](../crates/ah-rest-api-contract/src/completion_criteria.rs).
- Admission, evaluation, the validator's environment and bounds, the records
  and the texts shown to the agent:
  [`crates/ah-rest-server/src/completion_criteria.rs`](../crates/ah-rest-server/src/completion_criteria.rs).
- The triggers, the completion and the continuation:
  [`crates/ah-rest-server/src/executor/completion_gate.rs`](../crates/ah-rest-server/src/executor/completion_gate.rs);
  the exit trigger in `TaskExecutor::cleanup_completed_tasks` and the turn end
  and the withheld settlement in `handle_recorder_connection`
  (`RecorderRoutes::completion_relevance`), both in
  [`crates/ah-rest-server/src/executor.rs`](../crates/ah-rest-server/src/executor.rs).
- The launch fence's resolution:
  `SessionObligationStore::resolve_current_launch_fence_absent` in
  [`crates/ah-local-db/src/session_obligations.rs`](../crates/ah-local-db/src/session_obligations.rs).
- The notification kind:
  [`crates/ah-notification-routing/src/agent_session_completion.rs`](../crates/ah-notification-routing/src/agent_session_completion.rs).
- The CLI: `--completion-criteria` in
  [`crates/ah-cli/src/task.rs`](../crates/ah-cli/src/task.rs) and
  [`crates/ah-cli/src/supervised_cli_launch.rs`](../crates/ah-cli/src/supervised_cli_launch.rs).

## Verification

The executor tests are in
`crates/ah-rest-server/src/executor/tests/completion_criteria.rs`.

| Requirement     | Test                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| --------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| TCC-AREQ1, 2    | `ah-rest-api-contract` `test_tcc_*`; `ah-rest-server` `test_tcc_admission_refusals`, `test_tcc_criteria_survive_the_session_record`, `test_tcc_an_absolute_required_path_counts_only_inside_a_writable_path`; `ah-cli` `test_tcc_the_criteria_file_is_read_validated_and_needs_the_server_route` and `test_tcc_a_supervised_direct_launch_with_met_criteria_completes`                                                                                                                                                                                                                                                                                                                                                                                                                       |
| TCC-AREQ3       | `test_tcc_the_recorders_exit_settlement_is_withheld_for_a_session_with_criteria`; `test_tcc_without_criteria_ss15_is_unchanged` (negative control)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| TCC-AREQ3, 6, 7 | end to end, a real Claude Code against the scripted provider: `loop-modes` `test_tcc_a_rest_task_whose_agent_writes_its_report_completes` and `test_tcc_a_rest_task_that_fails_its_check_is_continued_and_completes`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| TCC-AREQ4       | `test_tcc_the_validator_gets_the_documented_environment`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| TCC-AREQ5, 7, 8 | `test_tcc_a_not_met_exit_notifies_and_continues_then_the_fix_completes`; `test_tcc_attempts_are_bounded`; `test_tcc_the_report_bounds_are_per_task`; `test_tcc_timeout_and_crash_are_validator_errors`; `test_tcc_texts_shown_to_the_agent_are_sanitized_and_bounded`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| TCC-AREQ6       | `test_tcc_a_met_exit_completes_a_supervised_session`; `test_tcc_a_met_turn_end_completes_a_live_session`; `test_tcc_a_met_exit_commits_through_an_outstanding_launch_fence`; `ah-local-db` `test_tcc_an_outstanding_launch_fence_is_resolved_for_a_completion`; `test_tcc_a_met_turn_end_of_an_agent_this_executor_does_not_hold_is_not_completed`                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| TCC-AREQ9       | `test_tcc_timeout_and_crash_are_validator_errors` (a working directory that leaves the workspace), `test_tcc_the_validator_gets_the_documented_environment` (nothing inherited, the trace shim's leave marker, no preload); `ah-rest-api-contract` `test_tcc_a_validator_program_is_absolute_or_a_bare_name`; `ah-rest-server` `test_tcc_the_validator_program_is_never_one_the_agent_can_write`, `test_tcc_a_validator_inside_the_workspace_is_never_run`, `test_tcc_only_the_servers_user_may_name_a_validator`, `test_tcc_create_session_refuses_a_validator_from_a_delegated_caller`, `test_tcc_a_sandboxed_caller_cannot_declare_completion_criteria`, `test_tcc_no_token_from_inside_a_sandbox_reaches_task_or_session_creation`, `test_tcc_a_report_cannot_close_or_reopen_its_quote` |
