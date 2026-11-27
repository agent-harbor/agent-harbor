# AH CLI: Inbox (`ah inbox`)

[← Back to CLI Overview](README.md)

---

> **Status:** ☐ Proposed (2026-10-23). `ah inbox list` is implemented (Inbox
> Prioritization M4, 2026-11-04) without `--executor` and `--launched-by`;
> `watch`, `next` and `prev` are not. Behaviour is specified in
> [Inbox-Prioritization.md](../Inbox-Prioritization.md); this page is the command
> surface (FM-AREQ16 in
> [Manager-Agent.md](../Manager-Agent.md#fm-areq16-cli-and-streaming-access-to-the-inbox)).

The inbox is the server's ordered list of items waiting for the operator: blocked
questions, ended turns, permission gates, login requests and async feedback
requests. These commands expose it to scripts, terminal tooling and managers, so
none of them has to re-derive what needs attention or in which order. Every command
reads the order the server's [next-item selector](../Inbox-Prioritization.md#next-item-selector)
computes; none computes its own.

All commands accept `--hub <NAME>` and resolve and authenticate it as
`ah session` does ([session.md](session.md#ah-session-list)). In Connected Servers
Mode the local daemon federates the inbox across connected hubs, and each item
names its hub.

> **Renamed.** [Fleet-Observability.md](../Fleet-Observability.md) FOBS-AREQ16 (operator
> decision, 2026-11-04) calls the central side a **hub** and replaces
> `--server <NAME|URL>` with `--hub <NAME>` in every command; this page now uses
> `--hub`. The code still implements `--server` and the `server` field of the item
> object until the rename lands there.
> [Fleet-Monitoring.md](../Fleet-Monitoring.md) (draft) writes `--hub` for
> `ah agent monitor` and relies on the three commands taking the same option.

## ah inbox answer, route and approve

☐ Proposed (2026-11-25), not approved
([Manager-Agent.md → FM-AREQ54](../Manager-Agent.md#fm-areq54-the-manager-answers-and-approves-inbox-items-with-ah-inbox)).
The commands a Manager (or a script) uses to act on an item, each a client of an existing route:

```text
ah inbox answer <ITEM_ID> <TEXT>     POST /api/v1/sessions/{sessionId}/feedback/{requestId}/respond
ah inbox approve <ITEM_ID>           POST /api/v1/sessions/{id}/permissions/{reqId}
ah inbox route <ITEM_ID> <SESSION>   POST /api/v1/sessions/{id}/prompt
```

☐ Open: what `route` means. No route re-assigns an inbox item today, so it is only a prompt to
another session unless the operator specifies more. `--hub <NAME>` as for `list`.

## ah inbox list

```text
ah inbox list [OPTIONS]

DESCRIPTION
  The inbox in selector order: one row per item with its position, kind, session
  (title, else id, with its host), its id and its one-line explanation; a
  blocked question's text follows on its own line.

OPTIONS
  --status <STATUS>          Only items of sessions in that lifecycle status
  --kind <KIND>              Only items of this kind (repeatable; `browser_handoff`
                             for the browser handoffs below)
  --json                     A JSON array of the item objects (shape below)
  --hub <NAME>                Target hub

  NOT IMPLEMENTED: `--executor <NAME|ID>` (only items of sessions running on
  that executor, globs on names, repeatable) and `--launched-by <ALIAS|ID>`
  (only items of sessions that session launched, directly or transitively). The
  inbox item names its session's host but not its executor or its launcher, so
  neither can be filtered on yet; FM9 adds them with `ah inbox watch`.
```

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

## ah inbox watch

```text
ah inbox watch [OPTIONS]

DESCRIPTION
  Stream inbox changes, one JSON object per line on stdout:
  `item.added`, `item.updated` (its priority, boost, position or draft
  changed) and `item.resolved` (answered, withdrawn, or its session ended).
  Starts with one `item.added` per current item unless `--since` is given.
  Exits when the connection ends, with a non-zero status the caller can restart
  on.

OPTIONS
  --since <EVENT_ID>         Resume after an event id; nothing in the gap is lost
  --until-event              Exit after printing the next change (or batch):
                             the blocking-wait form, for a background command
                             whose exit wakes its caller
  --executor <NAME|ID>       Only items of sessions running on that executor (globs on names; repeatable)
  --status <STATUS>          Only items of sessions in that lifecycle status
  --launched-by <ALIAS|ID>   Only items of sessions that session launched
  --hub <NAME>                Target hub
```

`--executor`, `--status` and `--launched-by` mean the same here as on `ah session list`
and `ah agent monitor` ([Fleet-Monitoring.md](../Fleet-Monitoring.md), draft, awaiting
operator approval). `--executor` is repeatable and takes globs on names, which extends
`ah session attach --executor <ID>`, and `--since` here takes an inbox event id, while
`ah agent monitor --since` also takes a cursor its own lines carry.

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
  --cursor <NAME>            The cursor to move (default: one per user and
                             client device). A tool that keeps its own place
                             names its own cursor
  --focus                    Also bring the item's session to the front in the
                             enclosing terminal multiplexer: focus the window or
                             pane already showing it, else open one per the launch
                             split mode (Agent-Activity-TUI-PRD.md, "Inbox and
                             progress in the status line")
  --json                     Print the item object
  --hub <NAME>                Target hub
```

The cursor is server state, so the WebUI's buttons, the session TUI's status line and
`ah inbox next` move the same cursor when they share a name, and different ones when
they do not.

---

[← Back to CLI Overview](README.md)
