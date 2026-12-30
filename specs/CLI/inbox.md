# AH CLI: Inbox (`ah inbox`)

[← Back to CLI Overview](README.md)

---

> **Status:** ☐ Proposed (2026-10-23), except `answer` and `approve`, approved 2026-11-26
> (below); `tag` and the search options of `list` were approved 2026-12-26
> (below). `ah inbox list` is implemented (Inbox
> Prioritization M4, 2026-11-04) without `--executor` and `--launched-by`;
> `watch`, `next` and `prev` are not. Behaviour is specified in
> [Inbox-Prioritization.md](../Inbox-Prioritization.md); this page is the command
> surface (FM-REQ16 in
> [Manager-Agent.md](../Manager-Agent.md#fm-req16-cli-and-streaming-access-to-the-inbox)).

The inbox is the server's ordered list of items waiting for the operator: blocked
questions, ended turns, permission gates, login requests and async feedback
requests. These commands expose it to scripts, terminal tooling and managers, so
none of them has to re-derive what needs attention or in which order. Every command
reads the order the server's [next-item selector](../Inbox-Prioritization.md#next-item-selector)
computes; none computes its own.

All commands are to accept `--hub <NAME>` and resolve and authenticate it as
`ah session` does ([session.md](session.md#ah-session-list)); until the rename below
lands, the implemented ones (`ah inbox list`, `answer`, `approve`, `tag`) take
`--server <NAME|URL>` instead, and refuse `--hub`. In Connected Servers
Mode the local daemon federates the inbox across connected hubs, and each item
names its hub.

> **Renamed.** [Fleet-Observability.md](../Fleet-Observability.md) FOBS-REQ16 (operator
> decision, 2026-11-04) calls the central side a **hub** and replaces
> `--server <NAME|URL>` with `--hub <NAME>` in every command; this page now uses
> `--hub`. The code still implements `--server` and the `server` field of the item
> object until the rename lands there.
> [Fleet-Monitoring.md](../Fleet-Monitoring.md) (draft) writes `--hub` for
> `ah agent monitor` and relies on the three commands taking the same option.

## ah inbox answer and approve

Approved 2026-11-26 (decided 2026-11-26 by operator, relayed by fm-mgr: B32;
[Manager-Agent.md → FM-REQ54](../Manager-Agent.md#fm-req54-the-manager-answers-and-approves-inbox-items-with-ah-inbox)).
The commands a Manager (or a script) uses to act on an item. Each reads the inbox
(`GET /api/v1/inbox`), finds the item by its id, and is a client of an existing route; neither adds a
server route:

```text
ah inbox answer <ITEM_ID> <TEXT>     POST /api/v1/sessions/{sessionId}/feedback/{requestId}/respond
                                     body {"response": {"text": TEXT}}
ah inbox approve <ITEM_ID>           POST /api/v1/sessions/{sessionId}/feedback/{requestId}/respond
                                     body {"response": {"confirm": true}}
```

`approve` uses the question-answer route, not `POST /sessions/{id}/permissions/{reqId}`: a
permission gate is a held agent question whose options carry ACP permission kinds, and answering it
with `confirm` selects its `allow_once` option and nothing else (never `allow_always`; a gate
without `allow_once` stays held and `approve` fails with the server's message), which releases the
agent ([Agent-Question-Automation.md → Answering a permission gate](../Agent-Question-Automation.md#answering-a-permission-gate)).
The `/permissions/{reqId}` route only records the decision in the session's log and releases
nothing, so it would approve silently without effect. A sandbox privilege gate or an egress gate has its
own routes (`/sessions/{id}/sudo-approvals/...`, `/domain-approvals/...`) and is not an inbox item.

- ☐ Not implemented. _Approved 2026-12-27 by the principles council (q-20261225T024409-627735)._ An `async_feedback` item that names no session (its id is
  `feedback:<requestId>`;
  [Inbox-Prioritization.md → How the server serves it](../Inbox-Prioritization.md#how-the-server-serves-it))
  is answered on its task's route, with the same body:
  `POST /api/v1/tasks/{taskId}/feedback/{requestId}/respond`, `{taskId}` being the item's `taskId`.
  An item that names neither a session nor a task is refused. Under a Manager's token that route asks
  for `feedback` in the default auto-answer set of the task's creator
  ([API.md → User Preferences](../REST-Service/API.md)), since there is no session to consent
  (as built; the text on Manager mandates, whose approval is pending, replaces this with the mandate of the task's workspace).
- `{sessionId}` is the item's session and `{requestId}` the request the item's agent parked
  under (the item's `requestId`). An item that names none cannot be answered or approved by the
  command and is refused, as is an unknown item id.
- `answer` takes a `blocked_question` or an `async_feedback` item. `approve` takes a
  `permission_gate` item only. An approval request (`approval_request`, a requirement), a
  `budget_approval_required`, an `areq_approval` and a `security_approval` item (decided through its
  sudo- or domain-approval route) are decided by a person: `ah inbox approve` refuses them with a
  message saying so and sends nothing, and the server refuses the routes that decide them
  (`/approval-requests/{id}/decision`, `/areqs/{key}/approve|reject`, `/proposals/{id}/approve`,
  `/conversation-dispatches/{id}/approve|reject`) to a Manager's token.
- The server and the credential resolve as for every REST command (`--hub`/`--server`, or
  `AH_API_BASE_URL` with `AH_JWT`, as in a Manager session).
- Under a Manager's token the route applies the consent rule: the mandate in force for the
  target session must cover the act
  ([Manager-Agent.md → The mandate and the consent rule](../Manager-Agent.md#the-mandate-and-the-consent-rule)):
  `answer` needs `questions` (or `all`), `approve` needs `permissions` (or `all`). The server decides
  by what the request is, not by the command: a held permission gate answered on this route, by
  `approve`, by `confirm` or by text such as "Allow once", needs `permissions`. Otherwise the
  server answers `403` (`manager_mandate_not_covered`, or `manager_mandate_unreadable`;
  approval: pending) and the command fails with that reason; under a
  mandate that covers no category, or cannot be read, no Manager act is admitted. An item of another tenant is `404`.

**`ah inbox route` is dropped** (decided 2026-11-26 by operator, relayed by fm-mgr: B33): to hand an item
to another session, brief it with `ah agent command message id:<SESSION_ID> --message <TEXT>` (a
Manager's token may send it to any session of its tenant, with no consent check: approved 2026-11-28
by operator, relayed by fm-mgr); that session fetches and answers the question if it wishes.

## ah inbox list

```text
ah inbox list [OPTIONS]

DESCRIPTION
  The inbox in selector order: one row per item with its position, kind, session
  (title, else id, with its host), its id and its one-line explanation; a
  blocked question's text follows on its own line, then, for an item that
  carries the mandate's verdict for its session (`manager.workspaceMandate`), a
  `manager:` line in the words of `ah session show` (`manager: may answer
  questions`). A
  hub's fleet items do not carry it (HHP-M3); `ah session show` has it.

OPTIONS
  --status <STATUS>          Only items of sessions in that lifecycle status
  --kind <KIND>              Only items of this kind (repeatable; `browser_handoff`
                             for the browser handoffs below)
  --live-blocking            Only the questions a running agent is blocked on
                             now (`blockingLive`); no browser handoffs
  --search <QUERY>           Only items matching the inbox search: tag names,
                             session names, `tag:<NAME>`, `session:<NAME>`
                             (Inbox-Prioritization.md, "Searching the inbox");
                             no browser handoffs
  --tag <TAG>                Only items tagged TAG (adds `tag:<TAG>` to the
                             search); no browser handoffs
  --session <QUERY>          Only items whose originating session's id, title,
                             handle or label contains QUERY as a whole token (adds
                             `session:<QUERY>` to the search); no browser handoffs
  --json                     A JSON array of the item objects (shape below)
  --server <NAME|URL>        The server to read: a catalog name or a URL (default:
                             the local daemon). `--remote-server` and the other
                             shared REST client flags are documented once in
                             README.md

  NOT IMPLEMENTED: `--hub <NAME>` (FOBS-REQ16; see "Renamed" above).
  The code takes `--server` until the rename lands.

  NOT IMPLEMENTED: `--executor <NAME|ID>` (only items of sessions running on
  that executor, globs on names, repeatable) and `--launched-by <ALIAS|ID>`
  (only items of sessions that session launched, directly or transitively). The
  inbox item names its session's host but not its executor or its launcher, so
  neither can be filtered on yet; Inbox-Prioritization M17 adds them with
  `ah inbox watch`.
```

**Live blocking questions** (approved 2026-12-18 by the operator, Ledger R94;
[Inbox-Prioritization.md → IP-AREQ-R94](../Inbox-Prioritization.md#live-blocking-questions)).
Every item object carries `blockingLive` (`true` only for a `blocked_question`
whose session is `running`) and, for a blocked question, `questionPayload`
(`{ "kind", "prompt", "options": [{ "id", "label", "description"? }],
"multiSelect", "native" }`) when the server recorded the agent's question.
Live blocking items lead the order, and their explanation starts "Running agent
blocked on it". A row whose payload has options shows them on an `options:` line
with the ids `ah inbox answer` may name. `--live-blocking` filters on the client,
so it works against a server that predates the field (which lists none); the
server filter is `GET /api/v1/inbox?live_blocking=true`. `ah inbox answer`
reaches a fleet item's own server through a daemon, and a daemon's session
through a hub.

**Tags and search** (☐ approved 2026-12-26;
[Agent-Feedback.md → AFB-REQ8](../Agent-Feedback.md#afb-req8-a-question-carries-free-form-tags-agents-change-at-any-time),
[Inbox-Prioritization.md → Searching the inbox](../Inbox-Prioritization.md#searching-the-inbox)).
A row whose item carries tags ends with them, `#bios #release-gate`, and every item
object carries `tags` when it has any. `--search`, `--tag` and `--session` combine
into one query that the server applies (`GET /api/v1/inbox?q=…`), after a daemon
merges its fleet, and the command applies again to what it reads, so a server that
predates the search lists only matches too (with no tags known to it, a `tag:` term
matches nothing there).

A filtered list keeps each item's `position` in the whole inbox. With nothing
waiting the list is empty and stderr says so. A read still running after 3 s
says so on stderr (`still loading the inbox (N s)`), and again every 10 s,
because a server that just restarted reads every session's history before it
answers; stdout carries only the list.

**Browser handoffs.** The person's inbox also holds the browser handoffs
waiting for them ([Browser-Command.md § Handing the page to a person](../Browser-Automation/Browser-Command.md#handing-the-page-to-a-person)):
Notification Routing requests to the `operator` role, not session items, so
the selector does not order them. `ah inbox list` reads the open ones as the
WebUI's inbox does (`GET /api/v1/notifications?recipient_role=operator&open=true&kind=…`)
and lists them after the selector's items, newest first, one row each:
`h<n>. handoff  <title> · <site> (<profile>)  <notification id>  waiting <wait>[, taken over after <time>] · answer in the WebUI`.
With `--json` each is an object of kind `browser_handoff`
(`{ "kind", "id", "title", "notificationKind", "site", "profile", "session": { "id" }, "enteredAt", "takenOverAt", "expiresAt" }`)
after the item objects. `--kind browser_handoff` keeps only them; another
`--kind`, or `--status` (a handoff has no session status), leaves them out.
Neither form ever prints the remote view's URL: the person opens the page
and answers in the signed-in WebUI. A hub without a notification store has
no handoffs to list.

## ah inbox tag

```text
ah inbox tag <ITEM_ID> [OPTIONS]

DESCRIPTION
  Change the tags of the feedback request behind an inbox item (an
  async_feedback item, or a blocked_question whose requestId names a feedback
  request) and print the tags it carries after the change. Reads the inbox to
  find the item, then PATCHes the request's tags: on its session
  (/api/v1/sessions/{sessionId}/feedback/{requestId}/tags), or on its task
  for an item no session raised (/api/v1/tasks/{taskId}/feedback/{requestId}/tags).
  An item that names no request is refused, as `ah inbox answer` refuses it.
  Through the local daemon, a connected server's item (one whose `server` is
  set) is changed on that server: the daemon forwards the session form to it
  and relays its answer or refusal. A connected server's item with no session
  cannot be tagged through the daemon (404); tag it with --server <its name>.
  A tag's unprintable characters (a server that does not enforce the rules may
  send one) are printed as \u{XXXX}, never raw.

OPTIONS
  --add <TAG>                Add a tag (repeatable)
  --remove <TAG>             Remove a tag, compared ignoring case (repeatable)
  --set <TAG>                Replace every tag with the --set tags (repeatable)
  --clear                    Remove every tag
  --json                     Print the response object ({id, taskId, sessionId, tags})
  --server <NAME|URL>        The server to read: a catalog name or a URL (default:
                             the local daemon). `--remote-server` and the other
                             shared REST client flags are documented once in
                             README.md

  NOT IMPLEMENTED: `--hub <NAME>` (FOBS-REQ16; see "Renamed" above).
  The code takes `--server` until the rename lands.
```

☐ _Approved 2026-12-26 by ZK (AFB-REQ8)._ `--set` and `--clear` exclude each other; with
neither, `--add` and `--remove` change the tags in place, and at least one option is
required. The rules a tag must meet are the server's
([Agent-Feedback.md § Tags](../Agent-Feedback.md#tags)); a refused tag fails the
command with the server's reason.

## ah inbox watch

```text
ah inbox watch [OPTIONS]

DESCRIPTION
  Stream inbox changes, one JSON object per line on stdout:
  `item.added`, `item.updated` (its priority, boost, position or draft
  changed) and `item.resolved` (answered, withdrawn, or its session ended).
  Starts with one `item.added` per current item. Exits when the connection
  ends, with a non-zero status the caller can restart on. The server keeps no
  history of a reader's inbox ([REST-Service/API.md → The inbox stream](../REST-Service/API.md#the-inbox-stream)),
  so a restarted watch starts again from the current items: an item that
  entered and left while no watch ran is not reported.

OPTIONS
  --until-event              Exit after printing the next change (or batch):
                             the blocking-wait form, for a background command
                             whose exit wakes its caller
  --executor <NAME|ID>       Only items of sessions running on that executor (globs on names; repeatable)
  --status <STATUS>          Only items of sessions in that lifecycle status
  --launched-by <ALIAS|ID>   Only items of sessions that session launched
  --hub <NAME>                Target hub
```

`--executor`, `--status` and `--launched-by` mean the same here as on `ah session list`
and `ah agent notifications` ([Fleet-Monitoring.md](../Fleet-Monitoring.md), draft, awaiting
operator approval). `--executor` is repeatable and takes globs on names, which extends
`ah session attach --executor <ID>`.

Event shape (the item object is the same as `ah inbox list --json`):

```json
{
  "event": "item.added",
  "eventId": 4182,
  "item": {
    "id": "0b6f…@1793826065000",
    "kind": "blocked_question",
    "session": {
      "id": "0b6f…",
      "title": "Rework the vault unsealing",
      "host": "nixos-ci-bare-002",
      "agent": "Claude",
      "status": "running"
    },
    "priority": "normal",
    "effectivePriority": "high",
    "boost": {
      "reason": "cache_warm",
      "reasons": ["cache_warm"],
      "deadline": "2026-10-23T14:02:11Z"
    },
    "position": 2,
    "explanation": "Normal priority, raised · cache warm, 3:12 left",
    "question": "Which branch should I rebase onto?",
    "enteredAt": "2026-10-23T13:41:05Z",
    "cacheWarmth": { "state": "warm", "deadline": "2026-10-23T14:05:11Z", "...": "..." }
  }
}
```

The item object is the one `GET /api/v1/inbox` serves
([REST-Service/API.md](../REST-Service/API.md#inbox)). Still to come with the
stream: the session's `alias` and `server` (for a federated inbox) and `draft`
([Drafts on the item](../Inbox-Prioritization.md#drafts-on-the-item)).

Stdout carries only events; diagnostics go to the log file
([Logging-Guidelines.md](../Logging-Guidelines.md)).

## ah inbox next / ah inbox prev

```text
ah inbox next [OPTIONS]
ah inbox prev [OPTIONS]

DESCRIPTION
  Move an inbox cursor and print the item it lands on. `next` is the top of the
  selector's order excluding the item the cursor is on; `prev` walks back through
  the items this cursor visited (Inbox-Prioritization.md, "Stability"). Exits 3
  when the inbox is empty.

OPTIONS
  --cursor <NAME>            The cursor to move (default: the user's `default`
                             cursor, shared by all of the user's devices and
                             front-ends). A tool that keeps its own place
                             names its own cursor
  --focus                    Also bring the item's session to the front in the
                             enclosing terminal multiplexer: focus the window or
                             pane already showing it, else open one per the launch
                             split mode (Agent-Activity-TUI-PRD.md, "Inbox and
                             progress in the status line")
  --json                     Print the item object
  --hub <NAME>                Target hub

  PLANNED with the commands: `--search <QUERY>`, `--tag <TAG>` and
  `--session <QUERY>`, as on `ah inbox list`, passed to the cursor route
  (`?q=`, `?tag=`, `?session=`) so the cursor moves through the matches only.
```

The cursor is server state, so the WebUI's buttons, the session TUI's status line and
`ah inbox next` move the same cursor when they share a name, and different ones when
they do not.

---

[← Back to CLI Overview](README.md)
