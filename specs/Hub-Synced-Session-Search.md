---
title: Hub-Synced Session Search
status: Draft
last_updated: 2026-11-30
---

# Hub-Synced Session Search

Authoritative requirements (operator, 2026-11-17 to 2026-11-30) for searching
every agent session and chat on the hub from any device. The design of the
archive and its index is [Fleet-Session-Archive.md](Fleet-Session-Archive.md);
the plan is [the milestones file](../milestones/2026-11-23-Hub-Synced-Session-Search.milestones.org).

## HSS-AREQ1: Scope is the OSS hub first

Operator, 2026-11-17: all sessions from all fleet hosts are indexed and
searchable on the hub (tenant zero, macbook-2012). Commercial tenants come
later; their per-tenant database and AgentHarborOS holder stay under FSA12 and
[Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md).

- _Observed by:_ the acceptance runbook of HSS7 on the OSS hub.

## HSS-AREQ2: New sessions are indexed automatically, by default

Operator: "I'd like all new sessions to be automatically index (this could be a
fleet setting, although it should also be the default in agent harbor)."

- A finished session is findable without an import step; live sessions are
  indexed as they grow. The fleet setting for the native import is separate and
  does not gate this.
- _Observed by:_ the HSS5 test that a new session is found by a phrase of its
  prompt within a minute.

## HSS-AREQ3: Chats from other services sync on demand

Operator: "I consider these on-demand sync operations. If possible, we can
recover the HMS store, if not, we'll have to do the re-import again."

- An on-demand operation brings ChatGPT-style chats into the hub index and is
  safe to re-run. The old HMS store is recovered if possible; otherwise the
  chats are re-imported.
- _Observed by:_ the HSS6 idempotence test.

## HSS-AREQ4: Chats made by Agent Harbor's browser automation are indexed on creation

Operator: "When agent harbor itself uses browser automation to create
sessions, it indexes them in the hub."

- _Observed by:_ the HSS6 test that such a chat is searchable without any sync.

## HSS-AREQ5: The WebUI search box sits where the storybook puts it and speaks the `?` filter language

Operator: the search must be in the WebUI "with the same position of the search
box as the design of the dashboard and task details page from StoryBook", and
(2026-11-24) must use the practice of `?` as the trigger that completes terms
such as `agent:` and `host:`.

- The box is the sidebar filter box of
  [WHOME-AREQ9](WebUI-PRD.md#whome-areq9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help),
  on the dashboard and on task details, with its `?` menu, the `?key:` alias
  and the placeholder ending "Type ? for help".
- _Observed by:_ the HSS4 Playwright test.

## HSS-AREQ6: The CLI serves humans and agents with the same query language

Operator: "There should be a CLI interfaces designed for both humans and agents
to find sessions matching various queries (sophisticated operators should be
available)."

- `ah search --sessions` speaks the WebUI's filter language, extended with the
  keys of HSS2, and has stable machine-readable output.
- _Observed by:_ the HSS2 operator matrix and the HSS3 end-to-end test.

## HSS-AREQ7: The search box searches everything, narrowed by a scope

Operator direction, 2026-11-30 (relayed by agent-upgrades): "the search box in
the WebUI's upper right searches EVERYTHING: session titles and handles,
session contents, issues, milestones, and so on."

- With no scope the box searches every kind of item at once.
- A scope filter narrows it. The scopes are `title:` (session titles),
  `session:` (session handles and ids), `content:` (session contents),
  `issue:` and `milestone:`. More scopes can be added through the key
  catalogue of HSS2 without changing the box.
- Session scopes are served by the hub's session index; `issue:` and
  `milestone:` by the daemon's workspace index (HSS8).
- _Observed by:_ the HSS2 operator matrix and the HSS8 end-to-end test.

## HSS-AREQ8: Typing `?` proposes the search scope and the other operators

Operator direction, 2026-11-30: keep the UX pattern the operator already uses in
the inbox and the sidebar filter box
([WHOME-AREQ9](WebUI-PRD.md#whome-areq9-the-sidebar-filter-box-speaks-the-filter-language-and-says-how-to-get-help)):
typing `?` opens a completion that proposes a **search scope** filter and the
other operators that affect the search (the shared filter language).

- The scope keys come first in the menu; choosing one inserts `key:` without
  the question mark; `?key:` stays an alias of `key:`.
- _Observed by:_ the HSS4 Playwright test.

## HSS-AREQ9: Global shortcuts focus the search box with a scope entered

Operator direction, 2026-11-30: global shortcuts focus the search box with a
scope operator already entered, so there is a quick shortcut for, for example,
searching only session titles.

- Direct key combinations, no chords (operator, 2026-11-30, relayed by
  agent-upgrades):

  | Action                                      | Key                      |
  | ------------------------------------------- | ------------------------ |
  | Focus the box, no scope (search everything) | Ctrl+K / ⌘K              |
  | Focus the box with `title:` entered         | Ctrl+Shift+K / ⌘+Shift+K |

- The other scopes (`session:`, `content:`, `issue:`, `milestone:`) have no
  dedicated keys; they are reached through the `?` completion
  ([HSS-AREQ8](#hss-areq8-typing--proposes-the-search-scope-and-the-other-operators)).
- The keys do not clash with an existing global shortcut. Left alone: Ctrl+N /
  ⌘N (new draft), Ctrl+M / ⌘M (manager message on task details), Ctrl+F and `/`
  (timeline search on task details), Ctrl+G, Ctrl+Shift+O. `/` is not used for
  global focus, because the timeline's search owns it on task details.
- The shortcuts are listed in the Keyboard Shortcuts table of the settings
  page.
- _Observed by:_ the HSS4 Playwright test: each combination focuses the box
  with the stated scope; neither fires while typing in another field.
