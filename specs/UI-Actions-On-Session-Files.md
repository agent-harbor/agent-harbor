---
title: UI Actions on Session Files
status: Draft
last_updated: 2026-11-25
---

<!-- cspell:words UIA requirement requirements SSR reprioritised reprioritise reprioritising principes flock fsync -->

# UI Actions on Session Files

> **Status:** Draft (2026-11-25). The WebUI side is built: the action service
> (`webui/app/src/components/changes-sidebar/ui-actions.ts`), its live client
> and its stand-in, the Feature Catalog renderer's direct writes with
> per-row pending, saved, conflict and not-saved states, and the requirement card's
> approve, reject and reword through the same service. The server and
> executor side (§ The server, § The holder) is specified here and not built;
> § Rust work items lists it.

## Summary

Some of what the operator does in the WebUI changes a file a session owns:
reprioritising a feature of a catalog the session wrote, approving, rejecting
or rewording a requirement card in a spec file the session holds. This spec is the
general principle for every such **UI action**: the server routes the action
to the process on the executor that holds the session; that process applies
the edit to the file in the session's workspace, as a structural edit, with
the races handled explicitly; and it then tells the session's running agent
what changed, through the agent notification channel, so the agent's model of
the file stays correct. A **comment** is not an action: it is a regular
operator message to the agent, as before.

The operator, 2026-11-25, answering "how should priority changes you make in
the Specs tab reach the file?":

> Write directly, but come up with some mechanisms that will try to deal with
> potential races. You also have to keep in mind that the files are on another
> computer. Most likely, we need to route the user action to the process on
> the executor that holds the current session. In the end, we can still
> notify the session about the edits the user made through the interface
> through the agent notifications mechanism (i.e. ah agent monitor and
> friends). This is a general principes for the actions the user takes
> through the UI (approving or rejecting Requirements, etc). Commenting on specs,
> requirements or features still delivers a regular operator message to the running
> agent

This replaces the staging of
[Specialized-Spec-Renderers.md](Specialized-Spec-Renderers.md) SSR-REQ10
(priorities staged, then sent to the Manager as one turn) and settles the
question that requirement left open.

## Terms

- **UI action**: an operator's edit of session-owned state through a UI
  control, with a fixed structural meaning: set a feature's `:priority:`,
  approve requirement `FM-REQ51`. Its kinds are enumerated (§ The actions); there is
  no free-form "write this file" action.
- **Comment**: the operator's words about a feature, a spec, a requirement or a
  selection. Always an operator message (UIA-REQ9), never an action.
- **The session's holder**: the process that holds the session's workspace
  and its notification queue on the machine the session runs on. It is
  one of:
  - the server itself, for a session it runs on its own machine (its
    `TaskExecutor`, the in-process local services);
  - an enrolled executor's daemon, for a session placed there
    ([Executor-Enrollment.md](Executor-Enrollment.md) §6, hosted or not);
  - a local daemon, for a **direct** session of that daemon's machine, reached
    over its reverse stream (`GET /api/v1/daemon-channel`,
    [REST-Service/API.md](REST-Service/API.md)).
- **Version**: `sha256:<lowercase hex>` of a file's bytes. SHA-256, not
  BLAKE3 (which the executor's workspace operations use internally), because a
  browser computes it with WebCrypto.

## Requirements

### UIA-REQ1: A UI action is routed to the session's holder, which applies it

An action names the session whose workspace holds the file, and the server
forwards it to that session's holder (§ Routing). The holder applies it to
the file in the session's **live workspace** (the view the agent works in: the
AgentHarborFS mount, the worktree, the checkout), never to a snapshot, a copy
or a commit of its own. The server never edits a session's files itself unless
it is that session's holder, and never builds a branch, a commit or a pull
request in place of an edit a live session holds (UIA-REQ8).

Why the holder and not the recorder: the holder already reads the session's
files for the WebUI (the file routes are answered there), serializes writes
to them (the per-file lock behind the workspace `write` operation's
compare-and-set), runs workspace operations as the session's identity, and is
the single writer of the session's notification queue
([Agent-Notification-Channel.md](Agent-Notification-Channel.md) § The daemon
is the single writer). The recorder (`ah agent record`) owns the agent's
terminal, not its workspace, so routing a file edit through it would add a hop
and a second writer and gain nothing.

### UIA-REQ2: The edit is structural, by identity, never a text patch

An action names what it edits by its identity in the file's format: a feature
by its file id (`export-formats`) and a drawer property (`:priority:`); a requirement by its id (`FM-REQ51`) in its governing spec file. The holder parses the
file it holds now, finds the target, and rewrites only what the action
changes (the value of one property line, one card's status marker and, for a
reword, the card's title and body), byte for byte the rest. A text patch made
against what the browser read would fail on any unrelated change, and succeed
wrongly on a moved one; a structural edit commutes with every change that did
not touch its target.

### UIA-REQ3: Races are settled by optimistic concurrency on the target

Each action carries what the operator saw: the file's **base version** (the
version of the text the UI read, when it knows it) and the target's **expected
value** (`from`: the priority on the badge the operator dragged; the card's
title and text as the operator read them). The holder applies it under the
file's lock:

1. The file's version equals the base version: apply.
2. Otherwise the file changed since the operator read it. The holder parses
   it and compares the **target's** current value with the expected one:
   - equal: the intervening change did not touch the target; apply
     (`rebased: true`);
   - already the action's new value: nothing to write; succeed
     (`noop: true`) — two operators, or a retry, made the same edit;
   - different: refuse with `409 base_mismatch`, carrying the file's version
     and the target's current value, and change nothing.
3. The target is gone (the feature file was deleted or renamed, the card was
   removed, the file is no longer of the action's kind): refuse with
   `409 target_missing`, carrying the file's current version.

The UI shows a refusal on the row (UIA-REQ10): the value the file holds now,
what the operator wanted, and a one-click **Re-apply** that sends the action
again with the current value as the expected one. The operator decides; the
holder never merges two writers' values of one field.

### UIA-REQ4: Writes to one file are serialized and atomic

- **One at a time per file.** The holder keys a lock by the workspace root
  and the file's path (canonical, below the root); the actions on one file run
  one at a time, in arrival order, and actions on different files run in
  parallel. A catalog's index rebuild (UIA-REQ6) holds the lock of the
  index for the rebuild. Agent Harbor's own writers of these files (`ah
research`, `ah feature-catalog rebuild-index`, `ah agent areq`) take the
  same lock: an advisory `flock` on
  `<workspace>/.ah/locks/<sha256 of the path>.lock`, a file the holder and
  the tools agree on and that a rename does not replace.
- **Atomic.** The new content is written to a temporary file beside the
  target (`.<name>.ah-action-<random>`), flushed (`fsync`), and renamed over
  the target, then the directory is flushed. The file keeps its mode. A link
  at the target, or on the way to it, is refused (`path_refused`), as the
  workspace operations refuse one
  ([Executor-Enrollment.md](Executor-Enrollment.md) §6.9, Confinement). A
  reader (the agent, an editor, the WebUI's file route) sees the old file or
  the new one, never a part.
- **Verified.** Before the rename, the holder diffs the new content against
  the content it parsed: anything outside the lines the action names is a
  bug, and the action fails (`500 action_failed`) with nothing written.

### UIA-REQ5: An agent writing the file at the same moment is detected, not prevented

The agent's own tools take no lock Agent Harbor can share: Claude Code's
`Edit` and `Write`, Codex's `apply_patch`, a shell `sed -i`. So the holder
cannot exclude them; it makes the window small and detects what slips
through:

- **A quiet period.** The holder applies only to a file whose modification
  time is at least 1 s old. A file written less than 1 s ago is waited on
  (re-checked every 250 ms) for up to 5 s; still busy, the action is refused
  with `503 file_busy` and `Retry-After: 2`, nothing written.
- **The agent's tools mostly refuse stale writes.** Claude Code refuses an
  `Edit` of a file modified since it last read it, and `apply_patch` refuses
  a hunk whose context changed, so the common outcome of a race is the
  agent's tool failing and the agent re-reading the file, now told why
  (UIA-REQ7).
- **A lost update is detected afterwards.** A tool that writes back a whole
  file it read before the action (a `Write` with stale content, a script) can
  undo the operator's edit. For 10 minutes after applying, the holder keeps
  the action's target and value; on each change of the file it re-parses
  the target. When the target no longer holds the action's value, the
  action's record becomes `overwritten` (with the new value and the time),
  and the next read of the action's record, and the catalog's next reload,
  show it to the operator as a conflict ("Changed after your edit was saved:
  now P7"), with **Re-apply**. The agent is not told again: it already was
  (UIA-REQ7), and the operator decides whether to insist.

### UIA-REQ6: A catalog's index follows its features

A feature catalog's `Feature-Index.org` is derived from its feature files
([Feature-Catalog.md](../ah-lib/specs/Feature-Catalog.md)): no tool writes it
by hand. After an action on a feature file, the holder rebuilds the
directory's index with the code `ah feature-catalog rebuild-index` runs, under
the index's lock, written the same atomic way, and reports the index's new
version beside the feature file's (`also`). A rebuild that fails leaves the
index as it was; the action stands, and the response says the index is stale
(`indexStale: true`), as does the agent's notification.

### UIA-REQ7: After applying, the holder tells the session's agent

The holder publishes one `operator.edited` event to the session's
notification queue ([Agent-Notification-Channel.md](Agent-Notification-Channel.md)),
the queue `ah agent notifications` and the hook and proxy deliveries read. It is a
class 3 kind (a message addressed to this agent: the operator acted on a file
the agent owns, and an agent that does not know acts on a stale model of it).
Like every class 3 event it carries a pointer, and its summary is composed by
Agent Harbor from fields it checked (ids validated as plain identifiers,
values from the format's enumerations), never from text the operator typed:

```json
{
  "kind": "operator.edited",
  "severity": "info",
  "source": "operator:webui",
  "summary": "the operator edited specs/Whiteboard/features/: export-formats :priority: P7 → P5; offline-mode :status: proposed → approved; Feature-Index.org rebuilt",
  "follow_up": "ah agent edits show oe_01JDA4",
  "trust": "substrate",
  "correlation_id": "operator-edit:specs/Whiteboard/features"
}
```

- **One line per burst.** Scrubbing a badge through four values is one
  decision. The holder publishes 2 s after the last action on a file (or a
  catalog directory), one event for the burst, listing each target's first
  `from` and last `to` (a value moved and moved back is left out); more than 8
  targets are counted ("and 5 more"). The burst's record is what `follow_up`
  shows: `ah agent edits show <id>` prints each action (who, when, the
  target, `from` → `to`) and the file's diff for the burst.
- **Free text stays behind the pointer.** A requirement reword or a rejection
  reason is the operator's words: the summary says "the operator reworded
  requirement FM-REQ51 in specs/Manager-Agent.md" or "rejected requirement FM-REQ51 (a
  reason is attached)", and `follow_up` shows the words.
- **A session that is not running** (paused, stopped, finished, but its
  workspace still on its holder) gets the event in its queue all the same;
  it is read when the session resumes. The response says which
  (`agent.notification`: `queued` with `monitorAttached`, or `not_running`).
- An overwritten action (UIA-REQ5) publishes nothing further.

### UIA-REQ8: An unreachable holder refuses the action; nothing is queued

When the session's holder cannot be reached now (its executor's connection is
down, the origin's reverse stream is not live), the server refuses the action
with `503 executor_unreachable` and changes nothing anywhere. It does **not**
queue it for later, and does not apply it elsewhere (a landing branch, a
server-side commit):

- a queued edit is made against a version that goes stale while it waits,
  and would apply, or conflict, long after the operator looked away;
- the operator would read "saved" for an edit that is not in the file the
  agent reads;
- an edit applied elsewhere diverges from the file the session keeps
  writing, and the session's next push conflicts with it.

An executor in its presence grace period (reconnecting,
[Executor-Enrollment.md](Executor-Enrollment.md) §6.7.1) is waited on for up
to 5 s before the refusal. The WebUI keeps the operator's intended value on
the row, marked **Not saved**, with **Retry** (UIA-REQ10), for as long as the
page is open; it does not persist it.

A request that reached the holder but whose answer did not come back in 15 s
is `504 executor_no_answer`: its outcome is unknown. A retry with the same
`Idempotency-Key` (UIA-REQ11) answers with the recorded outcome when the
holder applied it, and applies it when the holder never received it.

A session whose workspace no longer exists on its holder is `410
workspace_gone`: its files live on its branch now, and the UI offers the
comment path instead (a message to the Manager).

### UIA-REQ9: Comments are operator messages, not actions

A comment on a feature, an acceptance criterion, a spec range or a requirement goes
as a regular operator message, by the route it takes today: the changes
sidebar's Manager route
([Task-Details-Review-Sidebar.md](Task-Details-Review-Sidebar.md) RS-REQ18,
`ChangesApi.sendToManager`), into the conversation the item came from or a
new one, which delivers it to the running agent as an operator turn. It edits
no file and passes through no holder. A catalog's comments stay staged and go
as one turn (SSR-REQ16); its priorities and fields no longer do.

### UIA-REQ10: The UI shows each action's state where it was made

The control that made an action shows its state, on its own row or card:

| State                                   | What the row shows                                                                                                 |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| **Saving**                              | the new value, ringed, "saving…"                                                                                   |
| **Saved**                               | the new value, "was P7 · saved" until the file read back holds it; the agent was told (UIA-REQ7)                   |
| **Conflict** (`409`, or overwritten)    | the value the file holds now; "you set P5; the file now has P4"; **Re-apply P5** and **Keep P4**                   |
| **Not saved** (`503`, `504`, a failure) | the value the file holds (unchanged); "not saved: the session's machine is unreachable"; **Retry** and **Dismiss** |
| **Refused** (`410`, `422`, `403`)       | the value the file holds; the reason in words; **Dismiss**                                                         |

Rows do not jump on a saved priority (Feature-Catalog-WebUI.md § Sorting
Behavior): **Sort now** re-sorts. A saved edit leaves no bar at the bottom of
the catalog; the bar counts only the comments waiting to be sent.

### UIA-REQ11: Every action is idempotent by its key

The client sends an `Idempotency-Key` with each action: one per operator
intent (a drag that ends, a picked value, a click of Approve), reused when
the operator retries that intent (Retry after `503` or `504`), new for a
Re-apply after a conflict (a new intent against a new base). The holder keeps
each key's outcome for 24 hours, scoped by the session and the principal: a
replay answers the recorded outcome and applies nothing again; the same key
with a different body is `422 idempotency_key_reused`. On an enrolled
executor the action is a non-idempotent workspace operation, run behind the
executor's command journal
([Executor-Enrollment.md](Executor-Enrollment.md) §6.5), so a redelivered
command is answered from the journal.

### UIA-REQ12: requirement approve, reject and reword are actions when a session holds the card

A requirement card is a heading in its governing spec file
([Manager-Agent.md → Approving, rewording and rejecting](Manager-Agent.md#approving-rewording-and-rejecting)).
The card's **holder session** is the live session whose workspace is on a
branch that holds the card: of the ledger entry's `branches`, the one the
entry's `activeBranch` names, worked on by the session the Manager's active
branches name for it (`GET /api/v1/manager/changes`, `sessionId`).

- **Held by a session:** approve, reject and reword are UI actions on that
  session's spec file (§ The actions, `areq.*`): the holder flips the card's
  marker in place (approve: `[status:approved] [origin:developer]
[approved-by:<person>/<role>]`, with the edited title and text if any;
  reject: `[status:rejected]` with the reason; reword: the title and body,
  marker kept), and the agent is told. The card lands with the session's
  branch, as everything else the session writes; the approval's
  `landing.via` is `session`.
- **Held by no live session** (the card is on a mainline only, or its branch
  has no running session): the server's landing path stands — the commit on
  `areq/approve-<id>`, the landing queue or a pull request — because no
  session writes the file and nothing races.
- **Held by an unreachable session:** `503 executor_unreachable`
  (UIA-REQ8). The server does not fall back to the landing path, which would
  write a second copy of the card the session would then conflict with.

The approval is recorded in the ledger when the edit is applied (or the
landing commit prepared), not before: a refused action records nothing. The
expected value of a requirement action is the card's stage (`proposed`) and its
title and text as the operator read them; a card the agent reworded since is
a `409 base_mismatch` whose `current` is the card's `AreqEntry` now, and the
UI shows it so the operator approves what is there.

## The actions

| Kind           | Target                                                                    | Expected (`from`)                                               | Change (`to`)                                                                                                                |
| -------------- | ------------------------------------------------------------------------- | --------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| `feature.set`  | a feature file (`.../features/<id>.org`, its `* Feature` drawer), `field` | the field's value as the operator saw it, or `null` when absent | the new value: `priority` `P1`..`P10`; `status` one of the five statuses; `milestone` an id or `null` (removes the property) |
| `areq.approve` | the card `### <ID>:` in its governing spec file                           | `{stage: "proposed", title, text}`                              | the marker as UIA-REQ12 says, and the reworded title and text when given                                                     |
| `areq.reject`  | the card                                                                  | as `areq.approve`                                               | `[status:rejected]`, the reason under it                                                                                     |
| `areq.reword`  | the card                                                                  | as `areq.approve`                                               | the title and body; the marker kept (`proposed`, or `agent`-provenance cards, FM-REQ50)                                      |

`feature.set`'s edit: in the first `* Feature` heading's `:PROPERTIES:`
drawer, the line whose key is the field (case-insensitive) has its value
replaced, keeping its indentation and the spacing after the key; a missing
property is inserted before `:END:` with the drawer's indentation; `null`
removes the line. A file without the drawer is `target_missing`. The WebUI's
stand-in applies the same edit (`setFeatureProperty` in
`webui/shared/src/viewmodel/feature-catalog-vm.ts`), and its tests are the
reference cases the Rust implementation must pass too.

Text is compared after the normalization the requirement card uses (paragraphs
reflowed, whitespace collapsed), so reflowing a card is not a conflict.

Adding a kind is a spec change: a target the format spec defines, an expected
value, and the edit.

## REST API

### `POST /api/v1/sessions/{id}/file-actions`

Applies one UI action to a file of session `{id}`'s workspace, through its
holder. The operator's: an organization `owner` or `operator`; a request with
an agent session's credential (`AhSessionToken`, `AhSdkToken`) is `403`, as
for the requirement routes. `Idempotency-Key` is required (`400` without).

Request:

```json
{
  "path": "specs/Whiteboard/features/export-formats.org",
  "baseVersion": "sha256:9f2c…",
  "action": {
    "kind": "feature.set",
    "featureId": "export-formats",
    "field": "priority",
    "from": "P7",
    "to": "P5"
  }
}
```

`baseVersion` is optional (without it, only the target's expected value is
checked). The path is relative to the workspace root, checked by the
workspace path rule (`validate_relative_path`), and must be of the action's
kind (a feature file for `feature.set`, whose file name is `featureId`).

`200 OK`, applied:

```json
{
  "actionId": "act_01JDA4…",
  "state": "applied",
  "path": "specs/Whiteboard/features/export-formats.org",
  "version": "sha256:41ab…",
  "rebased": false,
  "noop": false,
  "also": [{ "path": "specs/Whiteboard/features/Feature-Index.org", "version": "sha256:…" }],
  "indexStale": false,
  "agent": { "notification": "queued", "monitorAttached": true }
}
```

Refusals are Problem+JSON with a `code`, and change nothing:

| Status | `code`                                       | Meaning, and what the body adds                                                                                 |
| ------ | -------------------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| `400`  | `idempotency_key_missing`, `invalid_request` | a malformed body or path                                                                                        |
| `403`  | `forbidden`                                  | not the operator's, or an agent credential                                                                      |
| `404`  | `session_not_found`                          | no such session for this tenant                                                                                 |
| `409`  | `base_mismatch`                              | the target changed: `current: { version, value }` (for a requirement, `current.areq`: the `AreqEntry` now)      |
| `409`  | `target_missing`                             | the file, feature or card is gone: `current: { version }` (`null` for a missing file)                           |
| `410`  | `workspace_gone`                             | the session's workspace no longer exists on its holder                                                          |
| `422`  | `action_invalid`                             | a value outside the format's enumeration, a path not of the action's kind, an `id` that does not match the file |
| `422`  | `idempotency_key_reused`                     | the key was used for a different body                                                                           |
| `503`  | `executor_unreachable`                       | the holder cannot be reached now: `via` (`executor` or `origin`), `retryAfterSeconds`                           |
| `503`  | `file_busy`                                  | the file was being written for 5 s (UIA-REQ5); `Retry-After`                                                    |
| `504`  | `executor_no_answer`                         | forwarded, no answer in 15 s; outcome unknown, retry with the same key                                          |

### `GET /api/v1/sessions/{id}/file-actions/{actionId}`

The action's record: the request, the outcome, and `state` now (`applied`,
`overwritten` with `overwrittenBy: { value, at }`). Kept as long as the
idempotency record (24 h).

### The file route's version

`GET /api/v1/sessions/{id}/files/content/{path}` answers with
`ETag: "sha256:<hex>"` (the version above, of the whole file, also on a
`206`), so a client takes `baseVersion` from it. A client without it hashes
the text it read (the WebUI does, with WebCrypto).

### The requirement routes

`POST /api/v1/areqs/{key}/approve`, `POST .../reject` and
`PATCH /api/v1/areqs/{key}` take, besides their bodies, `expect: { stage,
title, text }` (what the operator read) and an `Idempotency-Key`, and route
by UIA-REQ12. Their answers add the refusals above (`409 base_mismatch`
with `current.areq`, `503 executor_unreachable`, `504 executor_no_answer`)
and, when a session applied the edit, `appliedIn: { sessionId, path,
version }` and `approval.landing.via: "session"`. A request without `expect`
is checked against the stage alone, as before.

## Routing

The server resolves the session's holder from its record, never from the
request:

| The session                            | Holder                             | Carried as                                                                                                                                                                                                          |
| -------------------------------------- | ---------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| run by this server on its own machine  | the server (its `TaskExecutor`)    | an in-process call to the shared library (`ah-session-file-actions`), under the server's per-file lock                                                                                                              |
| placed on an enrolled executor         | that executor's daemon             | `PullRpcRequest::Workspace { session_id, root, op: WorkspaceOp::FileAction { idempotency_key, request_json } }`, non-idempotent, behind the command journal ([Executor-Enrollment.md](Executor-Enrollment.md) §6.9) |
| a direct session of a daemon's machine | that daemon (the session's origin) | a reverse-stream request `{"id", "kind": "fileAction", "sessionId", "idempotencyKey", "request": <the body>}`, answered `{"status", "body"}` on `POST /api/v1/daemon-channel/{id}`                                  |

- `root` is the session's workspace path from the server's durable record, as
  for every workspace operation. The executor checks the root by its
  workspace-root policy and runs the edit as the session's identity (the
  `ah server workspace-op` helper where the daemon is not that identity); the
  daemon itself holds the per-file lock, the idempotency records and the
  lost-update watch, and publishes the notification.
- `FileAction` writes outside `.ah/`, which the `write` operation never does.
  It is allowed exactly the file the action names, when that file is of the
  action's kind, and (UIA-REQ6) the index beside it; anything else is
  `path_refused`.
- A direct session's origin applies only to a session it uploads to this
  server, as for `prompt`: any other is `404 session_not_found`.
- The server waits 15 s for the holder's answer (`504` after).

## The holder

What the holder runs for one action, in order:

1. Look up the idempotency key: a recorded outcome is the answer.
2. Resolve the path below the root through a capability handle; refuse a
   link (`path_refused`), a missing workspace (`workspace_gone`).
3. Take the file's lock (UIA-REQ4); wait out the quiet period
   (UIA-REQ5).
4. Read the file; compute its version; parse it by the action's format.
5. Decide by UIA-REQ3; on a refusal, record it and answer.
6. Produce the edit; verify that only the target's lines differ; write
   atomically; for a catalog, rebuild the index (UIA-REQ6). A `noop`
   on a feature file (step 5: the file already holds the value, as after a
   retry of an action whose holder stopped between its write and its
   rebuild) rebuilds the index too when the index is older than the
   feature file.
7. Record the outcome under the key; start the lost-update watch.
8. Release the lock; answer.
9. Debounce, then publish `operator.edited` (UIA-REQ7).

**The lost-update watch** (UIA-REQ5) does not trust change notifications
alone. Besides re-parsing the target on each notified change, it re-parses
every watched target every 10 s, so a file system whose notifications can be
lost (a network or FUSE mount, a container bind mount) still records an
`overwritten` within the window. The watch is kept with the action's record:
a holder that restarts resumes the watch of every action applied less than
10 minutes earlier and re-parses its target at once.

## WebUI

- **The action service** (`components/changes-sidebar/ui-actions.ts`):
  `UiActionsApi.apply({ action, baseVersion, idempotencyKey })` →
  `UiActionOutcome` (`applied`, `conflict`, `unreachable`, `unknown`,
  `refused`). The live client posts `feature.*` actions to the file-actions
  route and `areq.*` actions to the requirement routes, and maps both routes'
  answers onto the same outcomes. The stand-in
  (`stand-ins/ui-actions.ts`) applies `feature.set` to the stand-in
  workspace's files with `setFeatureProperty`, and simulates an agent's
  concurrent edit of a field (a base mismatch, or a rebase when the agent
  touched another field), an unreachable executor, and an unknown outcome.
  `ChangesApi.actions` carries it to the sidebar.
- **Feature catalog**: a priority (badge drag, arrows, picker) and a
  feature's status (the detail's status menu) are written when set; the row
  shows UIA-REQ10's states. The bar at the bottom counts comments only.
- **requirement card**: Approve, Reject and the inline reword go through the
  service with the card as read as the expected value; a conflict reloads the
  ledger and says what changed; an unreachable holder says so and changes
  nothing.

## Rust work items

1. **`ah-session-file-actions` (new crate, pure):** the action types (serde,
   camelCase, as § REST API), `feature.set` on org (`setFeatureProperty`'s
   rules; port its test cases), the requirement card edits on Markdown (find
   `#{2,6} <ID>:`, the marker, title and body; reflow normalization), the
   decision of UIA-REQ3 (`apply(current_bytes, base_version, action) ->
Decision { Apply { bytes, rebased } | Noop | BaseMismatch { value } |
TargetMissing }`), and the "only the target's lines changed" check.
   Unit tests over fixtures, no I/O.
2. **Holder runtime (shared by the server and the daemons):** per-file lock
   map keyed by (canonical root, path); the `.ah/locks/<sha256>.lock` advisory
   `flock`; the quiet period; atomic write (temp, `fsync`, rename, directory
   `fsync`, mode kept, cap-std confinement, no links); the index rebuild
   through the `ah feature-catalog rebuild-index` code, after an edit and
   after a `noop` that finds the index older than the feature file;
   idempotency records
   (24 h, keyed by session, principal and key; the body's hash for
   `idempotency_key_reused`); the lost-update watch (10 min, notify-based
   with a 10 s re-parse of each watched target, resumed from the action
   records after a restart, record `overwritten`; § The holder).
3. **Notification:** register `operator.edited` in the agent channel's class
   3 allowlist (`ah-notification-routing`, the sink's admitted kinds); the
   per-file (per-catalog-directory) 2 s debounce and the burst record;
   publish through the daemon's queue (`QueueWrite append`); the summary
   composer from validated fields only; `ah agent edits show <id>` (prints
   the burst's actions and diff, the operator's words under a label saying
   they are the operator's).
4. **`ah-executor-control-proto`:** `WorkspaceOp::FileAction {
idempotency_key, request_json }`, non-idempotent
   (`PullRpcRequest::is_idempotent`), its result as `WorkspaceResult::Json`;
   `executor_workspace.rs` serves it (the helper applies the edit as the
   session identity; the daemon keeps the lock, the records and the
   publication); the write-scope rule of § Routing.
5. **Reverse stream:** the `fileAction` request kind in the daemon's
   daemon-channel client and the server's relay, with the upload-record check
   and the 16 MiB answer limit.
6. **REST server:** `POST /api/v1/sessions/{id}/file-actions` and `GET
.../file-actions/{actionId}` (the holder resolution of § Routing, the 5 s
   presence grace wait, the 15 s answer deadline, the error table); `ETag`
   on the file content route; the requirement routes' `expect`, `Idempotency-Key`,
   the holder-session resolution of UIA-REQ12, the ledger write only after
   the edit applied, `appliedIn`, `landing.via: "session"`; `ah_rest_api_contract`
   types for all of it.
7. **Agent Harbor's own writers take the lock:** `ah research`, `ah research
consolidate`, `ah feature-catalog rebuild-index`, `ah agent areq
propose|withdraw` take the `.ah/locks` advisory lock while writing.
8. **Tests:** the crate's unit tests; an integration test per route
   (local, enrolled executor with the journal redelivery, direct session over
   the reverse stream) with a concurrent writer (base mismatch, rebase,
   `file_busy`, an overwrite caught by the watch), an unreachable holder
   (`503`, nothing written anywhere), a `504` then a replay with the same key,
   and the `operator.edited` event read back through `ah agent notifications`.
