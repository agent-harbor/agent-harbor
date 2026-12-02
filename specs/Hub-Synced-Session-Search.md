---
title: Hub-Synced Session Search
status: Draft
last_updated: 2026-11-25
---

# Hub-Synced Session Search

Authoritative requirements (operator, 2026-11-17 to 2026-11-25) for searching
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
