---
title: Input Commands
status: proposed
last_updated: 2026-11-04
---

# Input Commands

> **Status:** ☐ Proposed, 2026-11-04. Nothing here is implemented. The
> authoritative requirements below were stated by the operator on 2026-11-04
> and become authoritative when the developer confirms them
> ([Spec-Driven-Development](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).
> Open choices are listed in [Open Decisions](#open-decisions).

## Overview

An input command is a command typed into an Agent Harbor input box that
returns results while the user is still typing: suggestions to pick from, or
results to open. `/search migration retry` lists matching sessions as the
words are typed; picking one opens it. Agent Harbor defines the commands and
the protocol that serves them. Its own input boxes use them, and any other
front-end can offer the same commands by adapting the protocol to its own
input mechanism.

## Authoritative Requirements

### FES-AREQ1: Input boxes offer commands that return results as you type

☐ Proposed. Agent Harbor's input boxes, first among them the one the global
Agent Harbor keyboard shortcut opens, have commands whose results (suggestions
or results) are displayed while the user types. Why: the operator wants to
find and open things from the box they are already typing in. Observed: typing
`/s migration` in the launcher shows matching sessions, updated with each
keystroke, and Enter opens the highlighted one.

### FES-AREQ2: Agent Harbor defines the commands; other front-ends consume them

☐ Proposed. Agent Harbor publishes its input commands and the protocol that
runs them, so another front-end offers them through its own general mechanism
for extending its input box with commands, without hard-coding them. Why: the
same commands should be available wherever the operator types. Observed: a
front-end that knows only this protocol lists Agent Harbor's commands and shows
their results, and a command Agent Harbor adds appears there with no change to
that front-end.

### FES-AREQ3: Search commands

☐ Proposed. `/search` (alias `/s`) searches the operator's sessions, and
`/search-chats` (alias `/sc`) searches their chat history. Observed: both
return results as described in FES-AREQ1, from every node the operator is
connected to.

### FES-AREQ4: Extension commands reach every front-end

☐ Proposed. A command an Agent Harbor extension contributes is offered by
every front-end that adapts this protocol, with no change to that front-end.
Why: the operator wants extensions written once for Agent Harbor to be usable
wherever they type. Observed: enabling an extension that contributes a command
makes it appear, and return results, in another front-end's input box.

### FES-AREQ5: Results can be rich

☐ Proposed. A command's result can be an arbitrary HTML box, not only a line
of text, as in launchers such as Find and Run Robot. Why: the operator wants
results that show more than a title (a session's summary, a chart, a
formatted preview). Observed: a result row in the launcher shows a formatted
box, and the same result shows as its text line in an input box that cannot
render HTML.

## Model

| Term              | Meaning                                                                                                                                                                |
| ----------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Input command** | A named command, with short aliases, that turns the text after it into a stream of results. Built in, or contributed by an extension ([Extensions.md](Extensions.md)). |
| **Kind**          | `results` (things to open: sessions, chats, files) or `suggestions` (text to insert into the prompt).                                                                  |
| **Query**         | One evaluation of a command for the current text. Each keystroke starts a new query that supersedes the previous one.                                                  |
| **Result**        | One row: title, subtitle, kind, the `agent-harbor://` URL that opens it, optional actions, and the node it came from.                                                  |
| **Surface**       | An input box that offers commands: the launcher, the WebUI composer, the TUI's task entry, or another front-end.                                                       |

## Discovery

Serves: FES-AREQ2, FES-AREQ4.

`GET /api/v1/input-commands?surface=<surface>` lists the commands a surface
may offer:

```jsonc
{
  "commands": [
    {
      "id": "search",
      "aliases": ["s"],
      "title": "Search sessions",
      "description": "Sessions whose prompt, messages or files match the text",
      "kind": "results",
      "argument": { "placeholder": "words or key:value filters" },
      "surfaces": ["launcher", "webui", "tui", "external"],
      "source": "builtin", // or "extension:<id>"
    },
  ],
}
```

**Names are unique.** A command's `id` and each of its aliases are unique
among all the commands a server offers, built-in and contributed together, so
a name or an alias identifies exactly one command. A contributed command whose
`id` or alias collides with one already registered is not registered, and the
conflict is reported in the Extension's status ([Extensions.md](Extensions.md));
built-in commands are registered first. An alias is lowercase letters and
digits only; an `id` may also contain `-`.

A front-end may expose the commands under a prefix of its own. Because names
and aliases are unique, one prefix for full names and one for aliases are
enough to reach every command, contributed ones included, with no per-command
mapping; the `id` stays the identity used in queries.

## Query

Serves: FES-AREQ1, FES-AREQ2.

`POST /api/v1/input-commands/{id}/query` with `{ "text": "...", "surface":
"...", "limit": 20 }` answers with a stream (Server-Sent Events, or
`application/x-ndjson`) of frames:

| Frame     | Carries                                                                        |
| --------- | ------------------------------------------------------------------------------ |
| `results` | One or more results, appended to what the query has shown so far               |
| `node`    | A node's progress: `searching`, `done`, `unreachable` (for federated commands) |
| `final`   | The query is complete; no more results follow                                  |
| `error`   | The command failed for this text; the message is shown in place of results     |

Every frame carries the query's `queryId`. A front-end cancels a superseded
query by closing its stream; the server stops work for a closed stream.
Results arrive as they are found, so the first rows show before slow nodes
answer, as in
[Federated-Session-Search.md](Federated-Session-Search.md#3-two-tier-search-fan-out-protocol--asynchronous-streaming-delivery).
A front-end may wait for a short pause in typing before querying; the server
does not rely on it.

## Results and activation

Serves: FES-AREQ1, FES-AREQ2, FES-AREQ5.

```jsonc
{
  "id": "ses-8f2c",
  "title": "Retry failed database migrations",
  "subtitle": "agent-harbor · codex · 2h ago · needs input",
  "kind": "session",
  "url": "agent-harbor://task/ses-8f2c",
  "actions": [{ "id": "copy-link", "title": "Copy link" }],
  "node": "server:home",
}
```

**Rich results** (FES-AREQ5). A result may carry `html`, an HTML fragment
shown in place of, or below, its title line; every result also has its title
and subtitle as the text form. A surface whose front-end descriptor lacks
`interactive_html` shows the text form. A surface that renders `html` does so
in a sandbox: no scripts unless the command is built in or its Extension is
trusted for it, no network requests, no access to the host page, and a height
limit beyond which the box scrolls. Contributed commands' `html` is sanitized
by the server before it is sent.

Opening a result goes through its URL, so each front-end opens it its own way
([Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md)). A `suggestions`
command's result carries `insert` (the text to put into the prompt) instead of
`url`. Results respect what the server withholds from the caller: a session
whose prompt is withheld is shown by its label, not by its prompt.

## Built-in commands

Serves: FES-AREQ3.

| Command         | Alias | Kind      | Answered by                                                                                                                          |
| --------------- | ----- | --------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| `/search`       | `/s`  | `results` | Federated session search ([Federated-Session-Search.md](Federated-Session-Search.md)), across every connected node                   |
| `/search-chats` | `/sc` | `results` | The chat-history index (`session_kind = "chat"`), with the WebUI history search's `key:value` filters ([WebUI-PRD.md](WebUI-PRD.md)) |

## Contributed commands

Serves: FES-AREQ2, FES-AREQ4.

An extension declares input commands in its `extension.toml`
([Extensions.md](Extensions.md)): id, aliases, title, kind, surfaces, and the
provider the server runs to answer a query (a command that reads the query on
stdin and writes result frames on stdout). Contributed commands run with the
extension's permissions, never with credentials the extension was not granted.

## Surfaces

- **Launcher** (the global-shortcut input box,
  [Slint-Tier1-Launcher-PRD.md](Slint-Tier1-Launcher-PRD.md)): offers every
  command for the surface `launcher` in its autocomplete list, beside its
  prompt sigils; results replace the list while a command is active.
- **WebUI composer and TUI task entry:** the same list and results, in their
  own controls.
- **Other front-ends:** through this REST surface; they choose how commands are
  named and mixed with their own.

## Current State

| Piece                                                | State                                                                                                  |
| ---------------------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| Launcher autocomplete for `@` and `/` sigils         | Implemented (`crates/ah-background/src/mentions.rs`, `view_model.rs`)                                  |
| Federated session search, streamed                   | `GET /api/v1/search/sessions?stream=true` ([Federated-Session-Search.md](Federated-Session-Search.md)) |
| Chat-history search                                  | `GET /api/v1/chat-history/sessions` and `/facets`                                                      |
| Input-command discovery, query stream, contributions | Not found                                                                                              |

## Open Decisions

| #   | Question                                                                                                               | Options                                                                                             |
| --- | ---------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| D1  | In the launcher, `/` already completes workflows (Task mode) and capabilities (Chat mode). Where do input commands go? | (a) Share `/`: command ids and workflow names must never collide; (b) a separate sigil for commands |
| D2  | Does a local front-end query the local daemon or the server?                                                           | The daemon, which fans out like federated search does (proposed)                                    |

## Related Specifications

- [Federated-Session-Search.md](Federated-Session-Search.md), [WebUI-PRD.md](WebUI-PRD.md) (history search)
- [Slint-Tier1-Launcher-PRD.md](Slint-Tier1-Launcher-PRD.md) (prompt sigils)
- [Extensions.md](Extensions.md), [Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md)
