---
title: External Conversation Routing
status: Draft
last_updated: 2026-11-18
---

# External Conversation Routing

## Overview

Agent Harbor lets users converse with the Manager Agent through
external networks. The first network is a chat platform (Telegram,
shipped in M0-M5; Slack/Discord/Teams/Zulip designed), but the same
abstractions also accommodate **issue trackers and code-collaboration
platforms** (GitHub, GitLab, JIRA, Bitbucket, Confluence, Linear, and
peers) where each issue/PR/page is a _bounded conversational thread_
rather than a room with a sliding window of messages.

The plumbing — install registration, identity binding, onboarding
flows, room/project routing, attention model, agent dispatch — is the
same regardless of whether the underlying network is a chat platform
or an issue tracker. This document defines the network-agnostic
routing model and names the seams every concrete adapter must
implement.

The Telegram-Chat initiative (see
[Telegram-Chat.milestones.org](../milestones/Telegram-Chat.milestones.org)) ships
the first concrete adapter. Slack, Discord, Teams, Zulip, GitHub,
GitLab, JIRA, Linear, and the rest ship later as additional
`ConversationalChannel` implementations behind the same dispatcher
and the same REST surface, with platform-specific differences
localized to their adapter crates.

### Two conversation styles unified

| Property             | **Chat-style** (rooms with ambient traffic)                        | **Thread-style** (issue / PR / page / topic)                                              |
| -------------------- | ------------------------------------------------------------------ | ----------------------------------------------------------------------------------------- |
| Examples             | Telegram group, Slack channel, Discord guild channel, Zulip stream | GitHub issue/PR, GitLab issue/MR, JIRA ticket, Linear issue, Zulip topic, Confluence page |
| ConversationUnit     | `SlidingWindow { default_n }`                                      | `BoundedThread`                                                                           |
| Context on invoke    | Last N un-addressed messages buffered locally                      | Full thread (body + all comments) fetched from network on demand                          |
| Attention model      | Buffer all, invoke on mention                                      | One inbound = one invocation candidate (no ambient stream)                                |
| Outbound destination | Same room                                                          | New comment on the same thread                                                            |
| Primary binding      | `chat_room_bindings` (room → workspace)                            | `chat_project_bindings` (project/repo/space → workspace)                                  |

Both styles use the same `chat_user_bindings` for per-user identity
linking and the same `chat_org_installs` for per-tenant network
installations.

### Naming note

The schema tables and trait keep the `chat_*` prefix despite covering
issue trackers and code-collab platforms, because the prefix denotes
"conversational binding" in the broadest sense. A future cleanup pass
may rename to `conv_*` once the M6 route-unification has landed; for
now we accept the imprecise name to avoid double migration churn.

## Two routing modes

Every chat network distinguishes one-on-one (private) chats from
multi-party (group/channel) chats. Agent Harbor routes them
differently because the **agent's context** is fundamentally different:

| Property       | **Private chat**                                                                       | **Group/room chat**                                                    |
| -------------- | -------------------------------------------------------------------------------------- | ---------------------------------------------------------------------- |
| Binding key    | `(channel_type, platform_namespace, platform_user_id)`                                 | `(channel_type, platform_namespace, platform_chat_id)`                 |
| Agent role     | Personal assistant — knows every workspace the user can reach across all their tenants | Workspace agent — pinned to ONE `(tenant, workspace)`                  |
| Disambiguation | Agent decides per prompt; may ask "which workspace?"                                   | None — the room IS the routing context                                 |
| Onboarding     | Per-user deep link (`?start=<jwt>` or equivalent) consumed once per tenant             | Per-group token (`/connect <jwt>`) ran in the group once per workspace |
| Multi-tenant   | Yes: one user can have bindings to several tenants on the same bot                     | No: one group binds to exactly one tenant/workspace                    |

The dispatcher's `MessageHandler` selection branches on chat type:

```text
on InboundMessage:
  match (channel_type, chat_type):
    (_, "private"):
      bindings = chat_user_bindings.list_active(channel_type, platform_namespace, platform_user_id)
      if bindings.empty: reply with onboarding hint
      else: dispatch_to_personal_assistant(bindings)
    (_, "group" | "supergroup" | "channel"):
      binding = chat_room_bindings.find(channel_type, platform_namespace, platform_chat_id)
      if binding.is_none: reply with "this room isn't connected" hint
      else: dispatch_to_workspace_agent(binding.tenant_id, binding.workspace_id)
```

Today the dispatcher's platform-bot fork in
`crates/ah-rest-server/src/channel_inbound.rs` only handles the private
case (M2 binding lookup). Adding the group branch is a future
milestone of the Telegram-Chat initiative; the bookkeeping below is
the shape it should land in.

## Schema (network-agnostic)

Two tables hold the binding state. They are deliberately **named without
a network prefix** so Slack/Discord land as new `channel_type` values
rather than new tables.

**External ID namespace.** A platform id is unique only within the id
space that issued it: a self-hosted GitLab, GitHub Enterprise Server,
Zulip, Jira or Mattermost instance numbers its users, projects and
streams from 1, and a Slack id is scoped to its workspace. Every binding
row therefore carries `platform_namespace`, the id space its platform
ids belong to, and every binding key and lookup includes it. Each adapter
declares its namespace rule (§ "`IdNamespace`"). The dispatcher takes the
namespace from the authenticated delivery, never from an unverified
payload field: the install that verified the delivery (its webhook
secret, its App signature or the poll worker that fetched it), or a field
of a payload whose signature verified. Two installs in the same external
org share a namespace, so one person reaches all their tenants through
one private chat.

### `chat_user_bindings` — per-tenant private-chat identity

```sql
CREATE TABLE chat_user_bindings (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_type    TEXT NOT NULL,         -- "telegram" | "slack" | "discord"
    platform_namespace TEXT NOT NULL,      -- the id space (§ "External ID namespace")
    platform_user_id TEXT NOT NULL,        -- Telegram user_id / Slack member id / Discord user id
    platform_chat_id TEXT NOT NULL,        -- the private chat handle, used for outbound routing
    tenant_id       TEXT NOT NULL,
    ah_user_id      TEXT NOT NULL,
    bound_at        TEXT NOT NULL,
    revoked_at      TEXT,
    last_seen_at    TEXT
);

CREATE UNIQUE INDEX chat_user_bindings_active_unique
    ON chat_user_bindings (channel_type, platform_namespace, platform_user_id, tenant_id)
    WHERE revoked_at IS NULL;
```

**Multi-tenant model**: one user can have multiple _active_ bindings
under one `(channel_type, platform_namespace, platform_user_id)` — one per tenant they
belong to. The personal-assistant handler loads the full set on every
inbound and gives the agent the list of tenants/workspaces the user can
reach.

The currently-shipped `telegram_user_bindings` table (Telegram-Chat M2)
is the precursor: it constrains one tenant per Telegram user via a
PK on `telegram_user_id`. The generalization requires a migration that
drops the PK constraint, renames the table, and adds the `channel_type`
column with default `"telegram"` for existing rows.

### `chat_room_bindings` — group chat pinned to a workspace

```sql
CREATE TABLE chat_room_bindings (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_type    TEXT NOT NULL,
    platform_namespace TEXT NOT NULL,       -- the id space (§ "External ID namespace")
    platform_chat_id TEXT NOT NULL,         -- the group's chat id (Telegram negative id, Slack channel id, ...)
    tenant_id       TEXT NOT NULL,
    workspace_id    TEXT NOT NULL,
    bound_by_ah_user_id TEXT NOT NULL,      -- audit: who ran /connect
    bound_at        TEXT NOT NULL,
    revoked_at      TEXT
);

CREATE UNIQUE INDEX chat_room_bindings_active_unique
    ON chat_room_bindings (channel_type, platform_namespace, platform_chat_id)
    WHERE revoked_at IS NULL;
```

No multi-tenancy here — a chat room is pinned to exactly one workspace.
If a team wants two workspaces routed through the same room, they
either create two rooms or use thread-based segregation (out of scope
for v1).

### `chat_project_bindings` — project / repo / space pinned to a workspace

```sql
CREATE TABLE chat_project_bindings (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_type       TEXT NOT NULL,        -- "github" | "gitlab" | "jira" | "linear" | "zulip" | ...
    platform_namespace TEXT NOT NULL,        -- the id space (§ "External ID namespace")
    platform_project_id TEXT NOT NULL,       -- repo numeric id / project id / stream id / team id
    platform_project_path TEXT,              -- denormalized display name (owner/repo, full path) — survives renames via webhook updates
    tenant_id          TEXT NOT NULL,
    workspace_id       TEXT NOT NULL,
    bound_by_ah_user_id TEXT NOT NULL,
    bound_at           TEXT NOT NULL,
    revoked_at         TEXT
);

CREATE UNIQUE INDEX chat_project_bindings_active_unique
    ON chat_project_bindings (channel_type, platform_namespace, platform_project_id)
    WHERE revoked_at IS NULL;
```

Used by issue-tracker and code-collab platforms where individual
issues/PRs/pages aren't bound individually — the project/repo/stream
they belong to is. The dispatcher resolves an inbound issue-comment
event by looking up `(channel_type, platform_namespace, platform_project_id)`.

**Always use numeric/UUID IDs** in `platform_project_id`, never
human-readable paths — GitHub repos, GitLab projects, JIRA projects,
and most others survive renames at the numeric-ID level but break at
the path level. The display-friendly path lives in
`platform_project_path` and is updated from the network's rename
webhooks.

**Multi-workspace projects**: same Flow A / Flow B picker as
`chat_room_bindings`. A workspace admin mints a project-bind token
from the WebUI for Flow A; an already-bound user invokes the bot
inside an issue (`@bot /connect`) and the bot offers them a picker of
workspaces they can reach for Flow B.

**Resolution order on inbound**: explicit `chat_room_bindings` row
(rare per-thread overrides) → `chat_project_bindings` row (the common
case) → no binding (silent, or hint).

## ConversationUnit — sliding window vs. bounded thread

Different network classes deliver context to the agent differently.
The `ConversationUnit` declaration on a `ConversationalChannel`
determines what the dispatcher does on invocation:

```rust
pub enum ConversationUnit {
    /// Chat-style: the room is the conversation; recent messages are
    /// the context; the bot reads ambient traffic and the agent sees
    /// a SlidingWindow of the last N un-addressed messages plus the
    /// addressed message.
    SlidingWindow { default_n: usize },

    /// Thread-style: the issue / PR / page / topic IS the
    /// conversation; the agent receives the FULL thread (body + all
    /// comments + relevant metadata) on every invocation.  No
    /// ambient buffering needed — the network is the source of truth.
    BoundedThread,
}
```

Examples:

- Telegram group / Slack channel / Discord guild channel / Teams
  channel → `SlidingWindow { default_n: 20 }`.
- Zulip stream → `SlidingWindow` at the stream level, but the
  _topic_ within a stream is `BoundedThread`. Adapters that have a
  finer-grained "topic" notion declare `BoundedThread` if the
  inbound's topic ID is taken as the conversation unit.
- GitHub issue / PR / discussion → `BoundedThread`.
- GitLab issue / MR / epic → `BoundedThread`.
- JIRA issue / Confluence page → `BoundedThread`.
- Linear / Shortcut / Height / Plane issues → `BoundedThread`.
- Asana / ClickUp / Monday / Trello tasks → `BoundedThread`.
- Azure DevOps work items / YouTrack issues → `BoundedThread`.
- Notion pages → `BoundedThread` (with the caveat that pages aren't
  conversational in the same way; comments tend to be clarifying
  rather than back-and-forth).

The agent's `chat_recent_history` / `chat_get_thread_context` tool
splits along this axis: `SlidingWindow` callers read from AH's
buffered `channel_messages` store; `BoundedThread` callers call
`ConversationalChannel::fetch_thread()` on demand, which translates
to a single GraphQL / REST round-trip per the adapter.

## Onboarding flows

### Private chat onboarding (per-user deep link)

The user-facing surface is "the bot's `?start=`-style deep link." Each
network has its own URL scheme; the payload is always a signed JWT
emitted by the AH REST server.

1. User opens a connect surface in the WebUI (or runs `ah manager
connect-me`) for the tenant they want to bind.
2. Backend mints a `chat_user_token` JWT with `(channel_type,
tenant_id, ah_user_id, scope: "user-bind", exp, jti)`. Signed with
   the M2 Ed25519 key.
3. Backend returns the deep link in the appropriate format:
   - Telegram: `https://t.me/<BotUsername>?start=<jwt>`
   - Slack: an `app_redirect` URL or per-workspace OAuth invite
     (precise shape depends on Slack's bot install model — TBD when
     Slack lands).
   - Discord: an OAuth bot-add URL with the JWT in the `state`
     parameter.
4. User opens the link from their device. The platform-specific client
   (Telegram, Slack, Discord) sends the bot a join/start command
   carrying the JWT.
5. The bot's `/start` handler validates the JWT (signature, expiry,
   anti-replay via the M2 `start_token_uses` table), inserts a row into
   `chat_user_bindings`, and replies with a confirmation.

The CLI's `ah manager join <network>` and the WebUI's "Connect <Network>"
button are both thin wrappers around step 3.

### Group chat onboarding (per-room workspace authorization)

Bots can't initiate group conversations; group invites are user-driven.
Crucially, the person setting up a group is often in _multiple_
workspaces (cross-tenant or multi-project), so the binding step must
**ask which workspace** rather than guess. Two interchangeable flows
both end in a `chat_room_bindings` row scoped to one
`(tenant_id, workspace_id)`:

**Flow A — WebUI-first (recommended for new rooms):**

1. In the WebUI, a workspace admin clicks "Connect a chat room to this
   workspace" on the workspace's settings page. The button is per
   workspace, so the choice is explicit.
2. Backend mints a `chat_room_token` JWT with `(channel_type, tenant_id,
workspace_id, scope: "room-bind", issued_to_ah_user_id, exp, jti)`.
3. WebUI shows the token + instructions per network:
   - Telegram: "Add `@AgentHarborBot` to your group, then send
     `/connect <token>` in the group."
   - Slack: "Invite `@AgentHarbor` to the channel, then run
     `/connect <token>`."
   - Discord: similar slash-command form.
4. Someone (any group member, doesn't have to be the token issuer) adds
   the bot to the room and runs `/connect <token>`. The room dispatcher
   validates the JWT (signature, expiry, JTI not seen) and writes a
   `chat_room_bindings` row.
5. From then on, addressed messages in the room route to the workspace's
   agent.

**Flow B — bot-first (recommended when a privately-bound user is
already in the group):**

1. Add `@AgentHarborBot` to the group.
2. A group member who is already privately bound (i.e. has a
   `chat_user_bindings` row) runs `/connect` with no token.
3. The bot replies _to that user only_ (Telegram: via reply mention;
   Slack/Discord: ephemeral message) with a list of workspaces the
   running user has access to across all their tenants: "Pick a
   workspace to bind this room to: 1) acme/web 2) acme/infra 3)
   beta-corp/api". Selection is via reply with a number, callback
   button, or slash sub-command (`/connect 2`).
4. The dispatcher writes the `chat_room_bindings` row directly,
   bypassing the JWT step (the user's `chat_user_bindings` already
   proves their identity + workspace access).
5. From then on, addressed messages in the room route to the chosen
   workspace's agent.

Flow B is the more natural UX when the room creator already chats with
the bot privately — they don't need to detour through the WebUI to mint
a token. Flow A remains for cases where nobody in the room is privately
bound yet (e.g., a fresh corporate group where someone added the bot
before any team member did the per-user onboarding).

`bound_by_ah_user_id` is populated from:

- Flow A: the JWT's `issued_to_ah_user_id` (whoever was logged into the
  WebUI when the token was minted).
- Flow B: the `ah_user_id` of the user whose `/connect` selection
  established the binding (looked up via their `chat_user_bindings`).

Either way, the audit trail names a specific AH user who is responsible
for the binding — and crucially, who **authorized the workspace** —
not whichever room member happened to add the bot.

### Authorization invariant

A room MAY only be bound to a workspace by an AH user who **has access
to that workspace at the moment the binding is created**. The handler
enforces this on both flows:

- Flow A: the WebUI-minted JWT carries `(tenant_id, workspace_id,
issued_to_ah_user_id)`. The room dispatcher re-checks that
  `issued_to_ah_user_id` still has access to that workspace before
  inserting the binding (catches the case where access was revoked
  between token mint and `/connect` consumption).
- Flow B: the dispatcher reads workspaces from the user's current
  membership and ONLY offers ones they can still reach. Selection of an
  inaccessible workspace is impossible by construction.

If access is revoked AFTER binding, the room binding stays in place
(the workspace is bound to the _room_, not to the binder personally) —
revocation only stops that specific user's outbound messages from
routing as them, not the entire room. To unbind, an admin uses the
workspace settings page or `ah manager rooms revoke <room-id>`.

### Issue assignment and label triggers

☐ Planned. An assignment of the bot to an issue, or its trigger label, starts
work only when the person who made it is linked to an Agent Harbor account that may
launch tasks in the bound workspace. A platform-role mapping alone is not enough. This is checked when the event is handled, not when the
binding is made. The default policy of the RBAC mapping, under which every room
member may use the agent, doesn't apply to these triggers. _Design choice, 2026-12-27._

### Group attention model

Bots receive **all** messages in a group (privacy mode off; see the
edge-case table) so they can build full conversational context. But
they don't fire the LLM on every message — that would burn model tokens
on small-talk that isn't addressed to the agent.

The room handler distinguishes two operations:

| Operation                                                                                                           | Triggered by                                                                                                                             | Cost                                 |
| ------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------ |
| **Buffer** — append message to the workspace's chat history (the same store the agent reads on its next invocation) | Every inbound message, regardless of recipient                                                                                           | DB write only; no LLM call           |
| **Invoke** — start (or continue) an agent session with the buffered context                                         | Any of: (a) bot username mention, (b) reply to one of the bot's messages, (c) recognized slash command (e.g. `/ask`, `/work`, `/status`) | DB write + LLM call + tool execution |

The buffered messages provide context for the agent's next reasoning
pass without requiring the bot to "interrupt" the conversation. When
someone @s the bot, the agent sees the recent un-addressed thread and
can answer "what was just decided?" coherently.

Retention of buffered-but-unaddressed messages mirrors the M0
idle-window session clustering: messages join the current session if
within the idle window of the most recent message; otherwise a new
session starts. The 30-min default applies.

## REST surface (network-agnostic)

Routes are designed once and shared by every chat network. **Network
goes in the request body** for AH-side operations — the schema is
identical across Telegram/Slack/Discord, and the network adapter is
selected server-side from the `network` field. **Network goes in the
path** only for the webhook receiver, where the network's servers are
the caller and the URL must be predictable per network.

### User-bind (private chat) operations

| Method | Path                         | Body / params                          | Description                                                   |
| ------ | ---------------------------- | -------------------------------------- | ------------------------------------------------------------- |
| POST   | `/api/v1/chat/start-tokens`  | `{"network", "tenant_id"}`             | Mint per-user start-token + return network-specific deep link |
| GET    | `/api/v1/chat/bindings`      | `?network=&tenant_id=` (both optional) | List the running user's private-chat bindings                 |
| GET    | `/api/v1/chat/bindings/{id}` | -                                      | Get one binding                                               |
| DELETE | `/api/v1/chat/bindings/{id}` | -                                      | Revoke a private-chat binding                                 |

Response of `POST /chat/start-tokens` includes:

```json
{
  "token": "<jwt>",
  "deep_link": "https://t.me/AgentHarborBot?start=<jwt>",
  "open_chat_url": "https://t.me/AgentHarborBot",
  "expires_at": "2026-06-02T15:11:00Z"
}
```

`deep_link` is the network-specific URL the user opens to start the
flow; `open_chat_url` is the network-specific URL for opening the
already-existing chat (used by the WebUI's "Online" indicator click
handler).

### Room-bind (group chat) operations

| Method | Path                       | Body / params                                       | Description                                 |
| ------ | -------------------------- | --------------------------------------------------- | ------------------------------------------- |
| POST   | `/api/v1/chat/room-tokens` | `{"network", "tenant_id", "workspace_id"}`          | Mint a single-use group-bind token (Flow A) |
| GET    | `/api/v1/chat/rooms`       | `?network=&workspace_id=&tenant_id=` (all optional) | List group-chat bindings                    |
| GET    | `/api/v1/chat/rooms/{id}`  | -                                                   | Get one room binding                        |
| DELETE | `/api/v1/chat/rooms/{id}`  | -                                                   | Revoke a group-chat binding                 |

Response of `POST /chat/room-tokens` includes:

```json
{
  "token": "<jwt>",
  "instructions": [
    "Add @AgentHarborBot to your Telegram group.",
    "In the group, send: /connect <token>"
  ],
  "expires_at": "2026-06-02T15:11:00Z"
}
```

The `instructions` array is filled per-network so the WebUI can render
the modal text without knowing the network's specifics.

### Webhook receivers (network → us)

The webhook URL **must** include the network in the path because the
URL is the contract the network operator (Telegram BotFather / Slack
app config / Discord webhook config) is given to call. The shape is:

| Method | Path                                                | Description                                                                |
| ------ | --------------------------------------------------- | -------------------------------------------------------------------------- |
| POST   | `/api/v1/chat/{network}/webhook/{secret}`           | Network-specific inbound delivery; secret resolves to a channel or install |
| POST   | `/api/v1/chat/gitlab/webhook/{install_id}/{secret}` | GitLab delivery to the hook the server registered for install `install_id` |

The `{network}` segment is `telegram` / `slack` / `discord`. The
`{secret}` segment is a per-channel value stored on the
`manager_channels` row, so a single bot's webhook can't be replayed
against another bot.

For an org-having network the `{secret}` is the install's routing secret
(`chat_org_installs.install_metadata.webhook_secret`), except for the two
forges below.

**GitHub** (operator decision 2026-11-18). A GitHub App has a single
App-level webhook URL for every installation (GitHub's REST API has only
`GET`/`PATCH /app/hook/config`, with no installation parameter), and Agent
Harbor runs one App that any tenant installs. So no per-install value can be
in the URL, and every installation's deliveries arrive at
`/api/v1/chat/github/webhook/{segment}`, where `{segment}` is the value fixed
at App registration and is not read. The handler:

1. verifies the App-level `X-Hub-Signature-256` (`sha256=` HMAC-SHA256 of the
   raw body under the App's webhook secret, the server's
   `github_webhook_secret` setting) in constant time **before it reads
   anything else** — the delivery id, the payload or any install. A missing
   or wrong signature, or a server with no App secret configured, is answered
   `401`;
2. resolves the installs by the signed payload's `installation.id`: every
   active GitHub install whose `install_metadata.installation_id` is that id.
   A payload without an installation, or an id no active install carries,
   resolves no install (the generic `404`). An id that several organizations'
   active installs carry resolves to each of them (operator decision
   2026-11-18, "apply in each, rows decide"): the delivery is processed once
   per install, each install read in its own organization's scope (on the
   real-hosted plane its signed transaction), and the rows decide what
   changes. The badge confirmation is the same ledger statement in every
   share: it confirms only the rows whose repository, number and merged head
   match a commit their users' sessions produced or saw
   ([Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) §2 item 3,
   "Matching"), so an organization with no such row is untouched and a repeat
   changes nothing. On a single-database deployment the conversation half
   (delivery dedupe, management events, bindings, dispatch) runs per install
   too: each install records its own delivery key
   (`{delivery id}/install/{install id}`; with a single linked install the key
   is the delivery id), and a share dispatches a comment only when the
   repository's project binding belongs to that install's organization, so a
   conversation is dispatched once, through the binding owner's install, and
   never through another organization's (the pause sweeper re-dispatches a
   queued copy under the same rule). Because the key depends on how many
   installs link the installation, a redelivery that arrives after a link was
   added or revoked can be processed once more. A failure in any install's
   processing answers `500`, so GitHub redelivers, and the installs that
   completed see a duplicate. The App signature is what proves the id is
   GitHub's, so this is not a lookup by a token alone (Hosted-Tenant-Isolation
   rule 4).

A GitHub install therefore carries no per-install routing secret or signing
secret: the install callback stores the installation id and mints neither.
Installs that predate this still hold the two keys, which nothing reads.

**GitLab** (operator decision 2026-11-17, option (a)). The server registers
each install's group hook (and a per-project hook) itself, so the URL can name
the install: `/api/v1/chat/gitlab/webhook/{install_id}/{secret}`, built from
the install's row id and its routing secret when the Group Access Token is
stored and when the webhook rescue re-registers the hook. The install
resolves only when both match an active GitLab install (the secret compared in
constant time); then the hook's own signature is verified (`webhook-signature`,
or the legacy `X-Gitlab-Token`). This is the only URL a GitLab delivery is
accepted on (operator decision 2026-11-18): the former one-segment
`/api/v1/chat/gitlab/webhook/{secret}`, resolved by the routing secret alone,
is served on no deployment, single-database ones included, and is answered
the generic `404`. A hook registered before the install id was in the URL
therefore delivers nothing until it is re-registered to the per-install URL,
an external step for the operator of each deployment (the webhook rescue, or
storing the Group Access Token again; `docs/operations/gitlab-cutover.md`,
Appendix B).

Both forge routes carry no user credential and authenticate by themselves, so
the tenant middleware exempts exactly those two shapes (the GitHub
one-segment route and the GitLab two-segment route with a numeric id); every
other chat webhook route still needs a tenant on a multi-tenant server. On the
real-hosted plane each resolves its install through an id-keyed SECURITY
DEFINER resolver; see [Hosted storage](#hosted-storage).

### Channel CRUD (existing surface, unchanged)

The existing `/api/v1/manager/channels[/...]` endpoints continue to
manage _the bots themselves_ (token, transport, public URL, branded
bot quota). Network selection happens via the channel-create body
field (`"type": "telegram" | "slack" | "discord"`), which already
matches this convention.

### Why network-in-body vs. network-in-path

The decisive question is "is the network a primary axis of routing
authority for this endpoint?"

- **Body**: For operations whose authorizer is the AH session
  (binding management, token minting), the network is just a
  parameter — putting it in the body keeps one route per logical
  resource and avoids growing the route table as networks are added.
- **Path**: For operations whose authorizer is the network itself
  (webhook receivers), the network is in the URL because the URL is
  the contract handed to that network's servers, and we want
  per-network rate-limiting / auth / parsing middleware to attach
  naturally to the path prefix.

### Migration from Telegram-Chat M2 routes

The Telegram-Chat M2 work landed these network-specific routes; they
are renamed to the generic shape above as part of the routing
unification:

| M2 (shipped, to be retired)                       | Replacement                                                          |
| ------------------------------------------------- | -------------------------------------------------------------------- |
| `POST /api/v1/telegram/start-tokens`              | `POST /api/v1/chat/start-tokens` (body adds `"network": "telegram"`) |
| `GET /api/v1/telegram/bindings`                   | `GET /api/v1/chat/bindings?network=telegram` (filter optional)       |
| `DELETE /api/v1/telegram/bindings/{id}`           | `DELETE /api/v1/chat/bindings/{id}`                                  |
| `POST /api/v1/channels/telegram/webhook/{secret}` | `POST /api/v1/chat/telegram/webhook/{secret}`                        |

Telegram-Chat is the only consumer of the old routes (no external
clients have shipped against them yet), so the migration is a
straight rename rather than a long-running aliasing exercise. The
generic routes are added first; the Telegram-specific ones are
deleted in the same patch.

## Cross-platform topology

Telegram is the easiest of the five target networks because every chat
is independent — no "server" concept above the chat. The other four
introduce a hierarchy above the room:

| Network  | Org-level                             | Room-level                  | Thread/topic              |
| -------- | ------------------------------------- | --------------------------- | ------------------------- |
| Telegram | (none)                                | chat (private/group/super…) | (none, mostly flat)       |
| Slack    | workspace (`T…`), Enterprise Grid org | channel (`C…`/`G…`/`D…`)    | `thread_ts`               |
| Discord  | guild (server)                        | channel + thread channels   | message_reference         |
| Teams    | Azure AD tenant + team                | channel + group chat        | every msg starts a thread |
| Zulip    | realm                                 | stream                      | topic (mandatory)         |

A bot in Slack/Discord/Teams/Zulip is installed **once per org**, then
gets event traffic from every room in that org it has been granted
access to. This adds a third table to the schema:

### `chat_org_installs` — per-tenant install of the bot in a network org

```sql
CREATE TABLE chat_org_installs (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id         INTEGER NOT NULL REFERENCES manager_channels(id),
    channel_type       TEXT NOT NULL,        -- "slack" | "discord" | "teams" | "zulip"
    platform_org_id    TEXT NOT NULL,        -- workspace_id / guild_id / team_id / realm_id
    platform_base_url  TEXT,                 -- Zulip realm URL; Teams serviceUrl; null for fixed-host networks
    access_token_enc   BLOB NOT NULL,        -- envelope-encrypted per-install bot token
    tenant_id          TEXT NOT NULL,
    installed_by_ah_user_id TEXT NOT NULL,
    installed_at       TEXT NOT NULL,
    revoked_at         TEXT,
    install_metadata   TEXT                  -- JSON: capability flags (RSC consents, granted intents, scopes)
);

CREATE UNIQUE INDEX chat_org_installs_active_unique
    ON chat_org_installs (channel_type, platform_org_id, tenant_id)
    WHERE revoked_at IS NULL;
```

The `chat_room_bindings` rows reference an org install indirectly via
`(channel_type, platform_namespace, platform_chat_id)`: the dispatcher
resolves the install that verified the delivery, takes the namespace
from it, and looks the room up within that namespace.

For **Telegram only**, there's no org layer — the `manager_channels`
row IS the install. `chat_org_installs` is empty for Telegram rows;
the dispatcher special-cases `channel_type = "telegram"` to skip the
org lookup. This keeps the existing M2-M5 code path unchanged while
the new layer lights up only for the org-having networks.

#### Hosted storage

On the real-hosted plane `chat_org_installs` is a PostgreSQL relation
(migration `20261116000100_chat_org_installs_hosted_store`, the SQLite
columns, keys and indexes) under the forced tenant floor on `org_id`, class
R of [Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#registry): the
request login holds SELECT, INSERT and UPDATE (nothing deletes an install;
revocation sets `revoked_at`) and USAGE on the id sequence. Every operation
that names the install's organization runs in that organization's signed
transaction: the install callbacks' insert, the install routes' reads, their
metadata updates and revocations, and
`GET /api/v1/chat-installs/{id}/placement-info`. Another organization's
install answers exactly as a missing one.

A forge webhook delivery resolves its install before any organization is
known through one of two SECURITY DEFINER resolvers converged by ah-migrate
([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#security-definer-resolvers)):
`chat_install_for_github_installation(p_installation_id)`, called only with
the `installation.id` of a payload whose App signature the handler has
verified, and `chat_install_for_gitlab_webhook(p_install_id, p_secret)`, keyed
by the hook URL's pair. Each returns the install's id and organization only;
the handler reads the install in that organization's signed transaction. Both
forge routes are exempt from the tenant middleware ([Webhook
receivers](#webhook-receivers-network--us)).

The other lookups that name no organization are refused on that plane: the
other networks' resolution by `{secret}`, the Slack event and slash-command resolution by team or enterprise, and
the poll supervisors' cross-tenant listings. The other
networks' webhook receivers are not exempt from the tenant middleware, which
answers a delivery `401` before its handler runs.

The conversation half of the GitHub and GitLab receivers has no hosted store:
`chat_webhook_deliveries` (the delivery dedup) and `chat_project_bindings`
exist only on single-database deployments. So on the real-hosted plane a
verified, resolved delivery runs the forge merge confirmation of the public
telemetry badges ([Public-Telemetry-Badges.md](Public-Telemetry-Badges.md) §2
item 3, idempotent without the dedup) and is then answered `200` with nothing
dispatched, as a delivery for an unbound repository is on a single-database
deployment. The GitHub management events (`installation.deleted`,
`installation_repositories`, `repository.renamed`) are not applied there
either, so an uninstall does not yet revoke the hosted install row.

### Per-tenant base URL handling

Telegram fixes the API host (`api.telegram.org`), but the other four
networks all have per-tenant URL components:

- **Zulip**: each tenant's realm has a different `https://<realm>.zulipchat.com` (Cloud) or arbitrary `https://chat.example.com` (self-hosted). Stored in `chat_org_installs.platform_base_url` and used as the base for every API call.
- **Teams**: each inbound activity carries a `serviceUrl` (regional Bot Framework endpoint). Cache it per-install on first activity; refresh on every inbound. Outbound calls MUST use the captured serviceUrl — hardcoding `smba.trafficmanager.net` works only for cold-start proactive messages.
- **Slack**: API host is fixed (`https://slack.com/api/`) but Enterprise Grid surfaces an `enterprise_id` alongside the workspace `team_id` — treat the grid as a parent install.
- **Discord**: API host is fixed; gateway WS endpoint is fetched per-bot via `GET /gateway/bot` (cache + refresh on disconnect).

The `ConversationalChannel` trait's `send` / `fetch_*` methods consume an
`OrgInstall` context that carries the resolved base URL — adapters are
URL-agnostic at the type level.

## Transport classes

Different networks need different inbound transports, and the M3 bot
supervisor (today: long-poll OR webhook per Telegram bot) must
generalize to three classes:

| Class                     | Networks                                                                    | Supervisor shape                                                                                                                                                                                                                                                                                                                                          |
| ------------------------- | --------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Long-poll**             | Telegram, Zulip (EventQueue)                                                | One `tokio::spawn`'d HTTP-GET loop per install; idempotent re-register on `BAD_EVENT_QUEUE_ID` (Zulip) / 409 (Telegram getUpdates conflict)                                                                                                                                                                                                               |
| **Push webhook**          | Telegram (alt), Slack Events API, Teams Bot Framework, Discord Interactions | The AH REST server's `POST /api/v1/chat/{network}/webhook/{secret}` is the receiver; no per-install task at all, just a routing table from secret → install. Slack is the exception: its request URL is app-level, so `POST /api/v1/chat/slack/webhook` routes by the payload's `enterprise_id`/`team_id` (`docs/operations/slack-cutover.md` Appendix A) |
| **Persistent gateway WS** | Discord (required), Slack Socket Mode (optional)                            | One `tokio::spawn`'d WebSocket task per install; heartbeat, resume tokens, exponential reconnect backoff; HA via DB-leader-lease (one replica owns the WS at a time)                                                                                                                                                                                      |

The supervisor's per-install state machine becomes a tagged enum over
the three classes. M3's existing `BotSupervisor` is generalized to
`OrgInstallSupervisor`, and the M3 token-conflict guard
(`getUpdates`-409 handling) becomes one of several per-class
reconnect/conflict policies. The class selection is part of the
`ConversationalChannel` impl's `recommended_inbound_transport()` (used at
install time to default the row; users can override where the network
supports multiple).

## Onboarding strategies

Telegram's `?start=<jwt>` deep-link is one of several patterns. The
`ConversationalChannel` trait surfaces an `OnboardingStrategy` enum so the
WebUI / CLI can render the right UX per network:

```rust
pub enum OnboardingStrategy {
    /// Telegram-style: open `<deep_link>`, bot consumes the JWT.
    DeepLink { deep_link: String, open_chat_url: String },
    /// Slack / Discord / Teams: OAuth2 / OIDC flow, AH receives the
    /// callback with a code, exchanges for the install's bot token.
    OAuth { authorize_url: String, callback_state: String },
    /// Slack alternative: bot has user's IM channel via
    /// `conversations.open`, sends an ephemeral button with embedded JWT.
    InRoomButton { post_to: PostTarget, payload: serde_json::Value },
    /// Zulip self-hosted with SSO: realm-owner pastes their bot's
    /// API key into AH; AH validates by calling `users/me`.
    PreSharedKey { provisioning_url: String },
}
```

Network → default strategy:

| Network  | Default strategy         | Notes                                                                 |
| -------- | ------------------------ | --------------------------------------------------------------------- |
| Telegram | DeepLink                 | Shipped in M2.                                                        |
| Slack    | OAuth (Sign in w/ Slack) | DM-based fallback also possible via `conversations.open`.             |
| Discord  | OAuth (`identify` scope) | DM-deep-link fallback also possible; OAuth has lower friction.        |
| Teams    | OAuth (Azure AD OIDC)    | Or RSC-gated app-install — depends on tenant deployment.              |
| Zulip    | DeepLink (DM-based)      | SSO available on self-hosted but heterogeneous; default to deep-link. |

The WebUI's "Connect <network>" button calls `POST /chat/start-tokens`
(or a per-strategy variant) and renders whichever strategy the
`ConversationalChannel` returned.

## Attention model capability per network

The "buffer all messages, invoke on mention" model from the Telegram
section above is **not** universally achievable. Each `ConversationalChannel`
implementation declares its capability:

```rust
pub enum AttentionCapability {
    /// Bot receives every message; classifier picks Buffer vs. Invoke.
    /// Telegram (privacy mode off), Slack, Discord (with MESSAGE_CONTENT
    /// intent), Zulip.
    FullReadActOnMention,
    /// Bot receives only @mention / DM / slash-command messages.
    /// Teams (channels, without RSC ChannelMessage.Read.Group consent).
    /// In this mode, context is backfilled via the network's history
    /// API at invoke time, not buffered ambiently.
    MentionOnlyBackfillOnInvoke,
    /// Hybrid: read-all in some rooms, mention-only in others.
    /// Teams with mixed RSC consent across channels.
    PerRoom(/* lookup callback */),
}
```

The dispatcher's group-attention classifier branches on this:

- **FullReadActOnMention** → existing M7 design: append every inbound to `channel_messages`, fire the LLM only on addressing signal.
- **MentionOnlyBackfillOnInvoke** → no ambient append; on a mention, call `fetch_recent_history(room, n)` via the adapter to populate context just-in-time.

Practically: Telegram, Slack, Discord (with the privileged intent),
Zulip → `FullReadActOnMention`. Teams → `MentionOnlyBackfillOnInvoke`
unless every bound channel has RSC consent (which is uncommon).

## Search & directory tool surface

The agent's tool set is uniform across networks at the AH layer; the
adapter routes each call to whichever native API is available, with
a fallback to AH's own buffered store.

| Tool                                                | Network mapping                                                                                                                                                                                                                             | Fallback                                                                                       |
| --------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| `chat_search_messages(query, room?, since?, limit)` | Slack: `search.messages` (needs user token + `search:read`). Teams: Graph `/search/query entityTypes:[chatMessage]` (OBO user-delegated). Zulip: `GET /messages narrow=...`.                                                                | Discord, Telegram: no native; search AH's `channel_messages` index built from buffered events. |
| `chat_get_user(handle_or_id_or_email)`              | Slack: `users.info` / `users.lookupByEmail`. Discord: `GET /users/{id}` + guild member endpoint. Teams: Graph `/users/{id}`. Zulip: `GET /users/{id}`. Telegram: `getChatMember`.                                                           | (none — direct API in all cases)                                                               |
| `chat_list_room_members(room_id)`                   | Slack: `conversations.members`. Discord: `GET /guilds/{id}/members` (privileged intent). Teams: Graph `/teams/{id}/members` (RSC). Zulip: `GET /streams/{id}/members`. Telegram: `getChatAdministrators` + `getChatMembersCount` (limited). | (limited for Telegram by API)                                                                  |
| `chat_recent_history(room_id, n)`                   | Slack: `conversations.history` (rate-limited!). Discord: `GET /channels/{id}/messages`. Teams: Graph `/channels/{id}/messages` (RSC). Zulip: `GET /messages narrow=...`. Telegram: `getUpdates` is not addressable for history.             | AH's buffered `channel_messages` store is always available; for Telegram it's the only source. |

The bottom-tier of `chat_search_messages` (AH's own buffered index) is
load-bearing for Discord/Telegram and a useful cache for Slack (whose
`conversations.history` was rate-limited to ~1/min for non-Marketplace
apps in 2025).

## RBAC role-mapping framework

The "optional RBAC" model is a per-tenant table that maps platform
roles to AH workspace roles:

```sql
CREATE TABLE chat_rbac_mappings (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    tenant_id         TEXT NOT NULL,
    workspace_id      TEXT,             -- null = applies tenant-wide
    channel_type      TEXT NOT NULL,
    platform_role     TEXT NOT NULL,    -- "telegram:admin" | "slack:workspace_admin" | "discord:role:<role_id>" | "teams:owner" | "zulip:moderator"
    ah_workspace_role TEXT NOT NULL,    -- "admin" | "operator" | "viewer" | "deny"
    created_at        TEXT NOT NULL
);
```

At message time the dispatcher resolves the inbound user's platform
roles via the adapter's `get_user_roles(platform_user_id, room_id)`,
applies any matching mappings, and short-circuits to "deny" if the
resolved AH role is `"deny"` or below the role required by the
attempted operation.

Default policy: empty mappings table → "every room member can invoke
the agent as the workspace's service account." It doesn't cover issue
assignments and label triggers
([§ Issue assignment and label triggers](#issue-assignment-and-label-triggers)).
Tenants opt into
tighter policies by populating the table. The mappings are
hot-reloadable (no bot restart) because the dispatcher reads them per
message via a small TTL cache.

## Cross-cutting enums (per-adapter declared)

Before the trait sketch, the enums below capture the axes along which
adapters differ. Adapters declare their position on each enum at
construction time; the dispatcher and supervisor branch on these
declarations.

### `ConversationUnit` (defined above in §"ConversationUnit")

`SlidingWindow { default_n }` vs. `BoundedThread`.

### `IdNamespace` — which id space a platform id belongs to

How the adapter derives `platform_namespace` (§ "External ID
namespace") from the install or the verified delivery:

- `Global` — the network issues ids unique across all its users
  (Telegram, Discord snowflakes, Matrix ids qualified by their server,
  email addresses, GitHub.com): the namespace is the network's canonical
  host.
- `Org` — ids are unique within an org of a shared service (a Slack
  workspace or Enterprise Grid org, a Jira Cloud site): the namespace is
  the install's `platform_org_id`.
- `Instance` — ids are unique within one server (self-hosted GitLab,
  GitHub Enterprise Server, Zulip, Mattermost): the namespace is the
  install's normalized `platform_base_url`.

### `BodyFormat` — outbound body encoding

```rust
pub enum BodyFormat {
    /// Plain Markdown (GFM-compatible). GitHub, GitLab, Bitbucket,
    /// Linear, Plane, Asana, ClickUp, Monday (in `body`), Gitea/Forgejo.
    Markdown,
    /// Telegram MarkdownV2 (escaping rules differ from GFM).
    TelegramMarkdownV2,
    /// Slack Block Kit (structured JSON) + mrkdwn legacy text.
    SlackBlockKit,
    /// Discord embeds + content (markdown subset).
    DiscordContent,
    /// Microsoft Teams Adaptive Cards (JSON schema v1.5).
    TeamsAdaptiveCard,
    /// Zulip-flavored Markdown (spoilers, math, ~~~quote blocks).
    ZulipMarkdown,
    /// Atlassian Document Format (JSON). JIRA, Confluence.
    Adf,
    /// HTML with platform-specific mention markup.
    /// Azure DevOps Boards (`data-vss-mention=...`).
    AzureDevOpsHtml,
    /// Plane / Notion (TipTap / Notion rich-text JSON).
    TipTapJson,
}
```

The trait's `send()` accepts an abstract `OutboundMessage` carrying
the agent's reply in **canonical Markdown**, and each adapter owns a
`render(&OutboundMessage) -> BodyForRequest` method that produces
the platform's wire format. ADF (`Adf`) and Adaptive Cards
(`TeamsAdaptiveCard`) are the high-cost cases; the rest are trivial
Markdown variants.

### `MentionResolution` — how the bot detects it's being addressed

```rust
pub enum MentionResolution {
    /// Scan comment/message body for `@<bot_handle>` substring.
    /// Most platforms: GitHub, GitLab, Bitbucket, ClickUp, Asana,
    /// Gitea, Telegram (with privacy off).
    StringMatch { bot_handle: String },
    /// Webhook payload includes a structured mention array; bot's
    /// user-id appears in it. Slack (`event.user`/`text.<@UBOT>`),
    /// Discord (`mentions[].id`), Telegram entities.
    StructuredField { field_path: String, match_value: String },
    /// Network's payload uses a typed mention node in the body tree.
    /// JIRA/Confluence ADF mention nodes, Notion rich-text mentions,
    /// Azure DevOps `data-vss-mention=...` HTML attribute, Plane
    /// TipTap mention nodes.
    StructuredBodyNode { node_type: String, attr: String, match_value: String },
    /// Platform pushes only the events where the bot is addressed.
    /// No parsing needed. Linear (`AppUserNotification`), MS Teams
    /// (channel-default-no-privacy-mode).
    EventDriven,
}
```

The classifier in M7's `group_attention.rs` reads this enum and picks
the right detection strategy. `EventDriven` adapters skip the
classifier entirely.

### `InstallationAuthModel` — per-tenant token shape

```rust
pub enum InstallationAuthModel {
    /// GitHub App: per-installation 1-hour token derived from the
    /// app's master RS256 JWT on demand. One master key, N tenants.
    GitHubAppLike { app_pem_path: PathBuf, installation_id_field: String },
    /// OAuth 2.0 access + refresh token, per-tenant.
    /// Atlassian, GitLab, Linear, Discord, Slack (Sign-in-with-Slack),
    /// Asana, ClickUp, Monday, Notion, Trello.
    OAuthWithRefresh { authorize_url: String, token_url: String, scopes: Vec<String> },
    /// Long-lived static API token, per-tenant; no refresh.
    /// Shortcut, Plane, Height (workspace API key), Telegram bot token,
    /// Zulip bot API key, Gitea PAT, YouTrack permanent token.
    LongLivedToken,
    /// Atlassian Connect lifecycle: per-install shared secret + JWT
    /// signed with HS256, plus RS256 lifecycle events signed by
    /// Atlassian.
    ConnectJwt { jwks_url: String, app_descriptor_url: String },
    /// Forge "remote backend" pattern: Forge descriptor + lifecycle,
    /// but the actual code runs on our infra. Required for Atlassian
    /// Marketplace listings post-2026.
    ForgeRemote { app_id: String, remote_url_path: String },
    /// Microsoft Bot Framework / Azure Bot Service: multi-tenant
    /// Entra app, per-install consent (RSC or tenant-admin).
    AzureBotFramework { entra_app_id: String, certificate_or_secret: AzureCredential },
}
```

The `OrgInstallSupervisor` picks the right token-acquisition strategy
per `chat_org_install` row by reading this enum off the adapter.

### `WebhookSignatureScheme` — inbound verification

```rust
pub enum WebhookSignatureScheme {
    /// HMAC-SHA256 of raw body, hex-encoded, in a named header.
    /// Most platforms.
    HmacSha256 { header: String, secret_source: SecretSource },
    /// HMAC-SHA1. Trello (legacy).
    HmacSha1 { header: String },
    /// Static shared-secret token comparison (weaker).
    /// GitLab legacy `X-Gitlab-Token`, Notion verification token.
    SharedSecretToken { header: String },
    /// JWT bearer in Authorization header, RS256 signed by the
    /// platform's JWKS.  Microsoft Teams Bot Framework, Atlassian
    /// Connect lifecycle.
    JwtBearer { jwks_url: String, expected_iss: String, expected_aud: String },
    /// Atlassian Connect product webhooks: HS256 JWT signed with the
    /// install's `sharedSecret`.
    ConnectJwt { /* secret looked up per install */ },
    /// IP allowlist as defense-in-depth (Linear offers this in
    /// addition to HMAC).
    IpAllowlist { cidrs: Vec<String> },
}
```

The shared `POST /api/v1/chat/{network}/webhook/{secret}` receiver
calls `verify_signature(headers, body)` on the adapter, which
matches on the enum and applies the right verification.

## `ConversationalChannel` abstraction (backend)

The existing `CommunicationChannel` trait in
`crates/ah-core/src/communication.rs` is too generic — it covers email,
CLI, and chat alike. Conversational networks (chat + issue trackers +
code-collab) share enough structure to deserve their own trait. Note:
this trait was previously called `ConversationalChannel`; renamed to reflect
issue-tracker support. The trait lands when the M6 unification ships.

```rust
#[async_trait]
pub trait ConversationalChannel: Send + Sync {
    /// Channel type identifier ("telegram", "slack", "github", "jira", ...).
    fn channel_type(&self) -> &str;

    /// Conversation unit (sliding window vs. bounded thread).
    fn conversation_unit(&self) -> ConversationUnit;

    /// Outbound body format. The dispatcher renders the agent's
    /// canonical Markdown reply into this format before send().
    fn body_format(&self) -> BodyFormat;

    /// Mention/addressing detection strategy.
    fn mention_resolution(&self) -> MentionResolution;

    /// Installation auth model — token acquisition strategy.
    fn auth_model(&self) -> InstallationAuthModel;

    /// Webhook signature scheme — inbound verification strategy.
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme;

    /// Bot username / handle for constructing deep links and "open chat" URLs.
    fn bot_handle(&self) -> &str;

    /// What inbound transport the dispatcher should use for a fresh install.
    /// Tenants may override where the network supports multiple (Slack: Events
    /// vs. Socket Mode; Telegram: long-poll vs. webhook).
    fn recommended_inbound_transport(&self) -> InboundTransport;

    /// What attention model this network supports.
    /// FullReadActOnMention for Telegram/Slack/Discord/Zulip; usually
    /// MentionOnlyBackfillOnInvoke for Teams.
    fn attention_capability(&self) -> AttentionCapability;

    /// The user-onboarding flow for binding a user to this network.
    /// Telegram: DeepLink; Slack/Discord/Teams: OAuth; etc.
    fn user_onboarding(&self, install: &OrgInstall, jwt: &str) -> OnboardingStrategy;

    /// Public URL that opens an existing private chat with the bot for a user
    /// (no payload).  Used by the WebUI's "Online" indicator click handler.
    /// Telegram: `t.me/<bot>`; Slack: `slack://user?team=T&id=Bxxxx`; etc.
    fn open_user_chat_url(&self, install: &OrgInstall) -> String;

    /// Public URL that opens an existing group chat (when the network supports
    /// stable per-room URLs).  May return None on networks where rooms don't
    /// have stable URLs (Telegram private supergroups by ID alone).
    fn open_room_chat_url(&self, install: &OrgInstall, platform_chat_id: &str) -> Option<String>;

    /// Parse an inbound payload into the network-agnostic InboundMessage shape.
    /// The payload origin depends on the transport class — long-poll batches,
    /// webhook POSTs, or gateway WS frames.
    fn parse_inbound(&self, raw: &serde_json::Value) -> Option<InboundMessage>;

    /// Send an outbound message; returns the platform-side message id.
    /// OutboundMessage carries optional thread/topic context for networks
    /// that thread (Slack thread_ts, Zulip topic, Teams replyToId, Discord
    /// message_reference).
    async fn send(&self, install: &OrgInstall, msg: &OutboundMessage) -> Result<String, ChatError>;

    /// Fetch recent room history when the attention model is
    /// MentionOnlyBackfillOnInvoke (Teams), or when the agent's
    /// chat_recent_history tool needs more than the buffered cache.
    /// Only meaningful for SlidingWindow adapters.
    async fn fetch_recent_history(&self, install: &OrgInstall, room_id: &str, n: usize)
        -> Result<Vec<InboundMessage>, ChatError>;

    /// Fetch a full bounded thread (issue/PR/page/topic body + all
    /// comments).  Only meaningful for BoundedThread adapters.
    /// One GraphQL/REST round-trip per the adapter's preference.
    /// Truncation policy: if total tokens exceed budget, keep body +
    /// most-recent-first comments + any comment matching the
    /// triggering reply chain.
    async fn fetch_thread(&self, install: &OrgInstall, thread_ref: &ThreadRef)
        -> Result<BoundedThread, ChatError>;

    /// Acknowledge an invocation on networks that require an
    /// immediate platform-side acknowledgement (e.g. Linear's 10-second
    /// agent-session "thought" deadline; Slack's 3-second slash-command
    /// reply deadline).  Default: no-op.
    /// Returns the platform's session token or message id, if applicable.
    async fn acknowledge_invocation(&self, install: &OrgInstall, inbound: &InboundMessage)
        -> Result<Option<String>, ChatError> { Ok(None) }

    /// Idempotency key extractor — pulls the unique delivery ID from
    /// inbound webhook headers so the dispatcher can deduplicate
    /// retried deliveries.  GitHub: X-GitHub-Delivery; GitLab:
    /// webhook-id; Plane: X-Plane-Delivery; etc.
    fn extract_delivery_id(&self, headers: &HeaderMap) -> Option<String>;

    /// Look up a user's network-side roles in a room (for RBAC mapping).
    /// Returns the network-side role strings as documented in chat_rbac_mappings
    /// (e.g. ["telegram:admin"], ["slack:workspace_admin", "slack:channel_member"]).
    async fn get_user_roles(&self, install: &OrgInstall, platform_user_id: &str, room_id: Option<&str>)
        -> Result<Vec<String>, ChatError>;

    /// Network-native search-messages tool, if available.
    /// Slack/Teams/Zulip: native. Discord/Telegram: returns None (agent falls
    /// back to AH's buffered channel_messages index).
    async fn search_messages(&self, install: &OrgInstall, query: &ChatSearchQuery)
        -> Option<Result<Vec<InboundMessage>, ChatError>>;

    // Admin surface (set name / commands / privacy) is per-network: Telegram
    // has setMyName/setMyCommands; Slack uses manifest updates; Discord uses
    // the developer portal + slash-command registration; etc.  Lives on a
    // per-network admin trait, not on ConversationalChannel itself.
}
```

The dispatcher and `OrgInstallSupervisor` are _already_ generic — they
speak `InboundMessage`/`OutboundMessage`/`BoundedThread` and
`OrgInstall`, and don't care which network is on the other end.
Today's `TelegramApiClient` is the network-specific half; as each
new chat platform OR issue tracker lands, it gets its own adapter
implementing `ConversationalChannel` and slots into the same
supervisor and dispatcher with no new abstract surfaces required.

## Testing strategy: mock only the LLM + the third-party platform

Every adapter ships with **two implementations** of its
`<Platform>ApiClient` trait — a Real one that hits the network and
a Mock one that replays scripted scenarios — plus a wiremock-based
HTTP edge for tests that exercise the real adapter's serialization
and auth-header construction.

The rule: **only the LLM and the external platform are mocked. AH
itself runs for real in every adapter test.** The dispatcher,
supervisor, message store, REST server, CLI, WebUI, DB — all the
parts of AH that exist to be tested — are wired up in their
production shapes. This is the same principle the existing
`acp-client-runs-scenario` E2E harness applies to LLMs; we extend
it to the conversational-channel surface.

See [Designing-Automated-Tests.md §"Mocking Third-Party External
Services"](../docs/contributors/Designing-Automated-Tests.md#mocking-third-party-external-services)
for the canonical test-shape and per-platform mock-surface table.

### Test-shape recap

| Phase                             | What runs                                                                                                                                                         |
| --------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Inbound webhook arrival           | Real AH REST server; test POSTs scenario-defined payload at `/api/v1/chat/{network}/webhook/{secret}`                                                             |
| Signature verification            | Real adapter's `verify_signature` (with the test fixture's secret)                                                                                                |
| Dispatcher routing                | Real `channel_inbound` dispatcher reading real `chat_org_installs`, `chat_room_bindings`, `chat_project_bindings` rows from a real (in-memory or tmp-file) SQLite |
| Thread fetch (BoundedThread only) | Real adapter via wiremock-served REST/GraphQL responses                                                                                                           |
| Agent invocation                  | Real `mock-agent` driven by a YAML scenario (or real agent via LLM API Proxy)                                                                                     |
| Outbound send                     | Real adapter; wiremock asserts on the outbound payload                                                                                                            |
| Storage                           | Real `channel_messages` / `chat_user_bindings` / etc. — assertions read directly from the DB                                                                      |

The only synthetic surfaces are:

1. The LLM (via LLM API Proxy or mock-agent's scripted scenarios).
2. The platform's HTTPS/WebSocket endpoint (via wiremock for HTTP;
   in-memory channel for WS gateways).

### Adapter Mock impl contract

The `Mock<Platform>ApiClient` is more than a "set up canned
responses" helper — it is a recording proxy that the test asserts
against:

```rust
let mock = MockSlackApiClient::new();
mock.expect_post_message()
    .with_channel("C-test-room")
    .with_body_contains("here is your PR review")
    .respond_with(json!({"ok": true, "ts": "1234.5678"}));

// ... dispatcher runs ...

assert!(mock.recorded_calls().iter().any(|c| matches!(c, SlackCall::PostMessage { channel, .. } if channel == "C-test-room")));
```

This shape is what `MockTelegramApiClient` (M2) already provides. New
adapters copy the pattern.

### Cross-network parity tests

When a feature is supposed to behave identically across networks
(Flow A onboarding, Flow B in-room workspace picker, attention-model
classifier, RBAC enforcement), it gets a parametrized parity test
under `tests/e2e-tests/acp-client-runs-scenario/chat_matrix_*.rs`
that runs the same scenario across every shipped adapter and asserts
identical observable outcomes. New adapters must add themselves to
the parity matrix as their final deliverable; this is the mechanism
that catches "Slack works but Discord doesn't" regressions before
merge.

## Personal-assistant agent role

The private-chat handler can't be the same conversation-dispatch handler
(`ConversationTaskHandler`, which replaced `RealAgentHandler`) that the
group/single-workspace path uses, because it has multi-workspace context
to manage. A new agent role — call it `PersonalAssistant` — surfaces
through a different `MessageHandler`. It needs:

- A tool to **list the user's tenants + workspaces** and recent
  activity in each (so the agent can answer "what was I working on?"
  without disambiguation).
- A tool to **dispatch a sub-prompt to a workspace's coding agent** —
  spawning a session in workspace `X` with a given message. Reuses the
  M0 dispatcher session machinery.
- A persistent **session-level pinned workspace** so multi-turn
  conversations don't re-ask. Stored on the M0 idle-window
  `session_id` so the existing 30-min clustering still applies.
- **☐ Stale conversation resumption via Fork-from-Main-Manager (`FM-AREQ27`)**:
  While a conversation thread is active within the 30-minute stickiness window
  (`conversation-stickiness-secs`) and the workspace's canonical Manager session has
  not rolled over, follow-up turns stay sticky to the conversation's Manager fork.
  When a user resumes a conversation thread that has been idle beyond the stickiness
  window (or after the canonical Manager has received `ah agent notifications` updates or
  performed a zero-compaction rolling restart), continuing inside the old fork would
  miss recent fleet/spec state and hit an expired prompt cache. Instead, the router
  **forks the latest state of the canonical Manager session** (`FM-AREQ25`) and injects
  a reference to the old conversation (`prior_session_id`, transcript path, and the
  last $M$ turns inline) so the resumed conversation acts on the newest Workspace
  Index, Manager Behavior Files, and Manager Journal with a warm cache.

This is a meaty piece; it gets its own milestone file when the work
starts. The Telegram-Chat M2 `AckHandler` and conversation dispatch stay as
the fallback for single-tenant / single-workspace users.

## Edge cases

| Case                                      | Behaviour                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ----------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| User revoked from a tenant                | Set `revoked_at` on the matching `chat_user_bindings` row; bot replies "your access to <tenant> was revoked" on next inbound. The other tenant bindings stay live.                                                                                                                                                                                                                                                                                                                                                                                    |
| Install revoked with work in flight       | Revocation fences the install. Every inbound delivery, queued dispatch and outbound send re-reads the install and does nothing for a revoked one, so a reply composed before the revoke is not sent after it; a request already handed to the network is not recalled. Agent work that is running at the revoke may finish, and its replies are recorded in the session and not sent. The revoke goes through the network's install API, which also stops the install's poll or sync worker. User and room bindings are not revoked with the install. |
| User leaves all tenants                   | Final binding revoked → bot tells them to reconnect via the WebUI.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| Group rejoined / bot removed and re-added | Re-add fires a `my_chat_member` event; the bot replies with a "this room isn't connected; run `/connect` to bind again" hint.                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Group rebound to a different workspace    | New `/connect <token>` row supersedes the old one (set `revoked_at` on the old, insert the new). Audit trail preserved.                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Tokens reused (replay)                    | Caught by the `start_token_uses` JTI seen-set table introduced in Telegram-Chat M2; reused for room tokens too.                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Bot privacy mode (Telegram)               | Privacy mode is **OFF** on the platform bot so the bot receives every message in a group (full context). The room handler **buffers all messages into the workspace's chat history** but **only invokes the LLM / takes action when the bot is explicitly addressed** — `@<BotUsername>` mention, reply to one of the bot's messages, or a recognized slash command. Background traffic accumulates context for free without burning model tokens. See the "Group attention model" section below.                                                     |
| Bot in a room without a binding           | The bot stays silent except for the `/connect` reply path. Don't auto-greet — that's spam. Pre-binding messages are NOT buffered (no workspace to attribute them to).                                                                                                                                                                                                                                                                                                                                                                                 |
| Cross-tenant data leak via private chat   | The personal-assistant handler must enforce per-tenant scoping when dispatching to workspaces. The `ConversationalChannel` itself doesn't enforce this; the handler does.                                                                                                                                                                                                                                                                                                                                                                             |
| User in zero tenants but sends `/start`   | Reject — the JWT's `tenant_id` must reference an active tenant the `ah_user_id` belongs to at consumption time, not just at issuance time.                                                                                                                                                                                                                                                                                                                                                                                                            |

## Per-network feature matrix — chat platforms

Compiled from the per-network research findings (cited in the
respective per-network adapter design docs once those land). The
columns track concerns that affect the AH abstraction.

| Concern                     | Telegram                     | Slack                                                          | Discord                                                            | Teams                                                           | Zulip                                                |
| --------------------------- | ---------------------------- | -------------------------------------------------------------- | ------------------------------------------------------------------ | --------------------------------------------------------------- | ---------------------------------------------------- |
| ConversationUnit            | SlidingWindow                | SlidingWindow                                                  | SlidingWindow                                                      | SlidingWindow (channels)                                        | SlidingWindow (stream) / BoundedThread (topic)       |
| Install scope               | per-chat                     | workspace (+ per-channel invite)                               | guild                                                              | personal / team / groupChat scope                               | realm-wide bot, subscribe per stream                 |
| Org-level table needed      | no                           | yes (`team_id`)                                                | yes (`guild_id`)                                                   | yes (`tenant_id` + `team_id`)                                   | yes (`realm_id` + base URL)                          |
| Per-tenant base URL         | no                           | no (Grid: `enterprise_id` is a parent context)                 | no (gateway URL per-bot, cacheable)                                | yes (regional `serviceUrl` per inbound)                         | yes (realm URL, can be self-hosted)                  |
| Default transport           | webhook (or long-poll)       | webhook (Events API)                                           | gateway WS (required)                                              | webhook                                                         | long-poll (EventQueue)                               |
| Attention model             | FullReadActOnMention         | FullReadActOnMention                                           | FullReadActOnMention (with `MESSAGE_CONTENT`)                      | MentionOnlyBackfillOnInvoke (or FullRead w/ RSC)                | FullReadActOnMention                                 |
| Privileged consent          | none                         | scope-per-OAuth-install                                        | `MESSAGE_CONTENT` privileged intent (>100 guilds → Discord review) | RSC `ChannelMessage.Read.Group` (team-owner consent at install) | none                                                 |
| BodyFormat                  | TelegramMarkdownV2           | SlackBlockKit                                                  | DiscordContent                                                     | TeamsAdaptiveCard                                               | ZulipMarkdown                                        |
| MentionResolution           | StringMatch                  | StructuredField (`<@UBOT>`)                                    | StructuredField (mentions[])                                       | EventDriven (channel-default)                                   | StructuredField (flags.mentioned)                    |
| InstallationAuthModel       | LongLivedToken               | OAuthWithRefresh                                               | OAuthWithRefresh                                                   | AzureBotFramework                                               | LongLivedToken                                       |
| WebhookSignatureScheme      | (long-poll, none)            | HmacSha256 (`X-Slack-Signature`)                               | (gateway WS, none)                                                 | JwtBearer                                                       | (long-poll, none)                                    |
| User onboarding             | DeepLink (`?start=<jwt>`)    | OAuth (Sign in w/ Slack) or DM-button                          | OAuth (`identify` scope) or DM-deep-link                           | OAuth (Azure AD OIDC)                                           | DeepLink (DM-based)                                  |
| Native message search       | no                           | yes (`search.messages`, user-token only)                       | no                                                                 | yes (Graph `/search/query`, OBO user-delegated)                 | yes (`GET /messages narrow=...`)                     |
| User directory API          | limited (`getChatMember`)    | yes (`users.*`)                                                | yes (`/guilds/{id}/members`)                                       | yes (Graph `/users`)                                            | yes (`GET /users`)                                   |
| Threading                   | linked discussions (limited) | `thread_ts`                                                    | `message_reference` + thread channels                              | every msg starts a thread (`replyToId`)                         | mandatory `topic`                                    |
| Outbound rate limit (rough) | ~30 msg/s/bot                | ~1 msg/s/channel (postMessage)                                 | per-route + global 50 req/s                                        | ~8 msg/s/bot                                                    | per-realm configurable                               |
| Notable Rust crate          | `teloxide` / custom          | `slack-morphism`                                               | `twilight` (trait-friendly)                                        | none mature — roll trait                                        | none mature — roll trait                             |
| Biggest gotcha              | none material                | `conversations.history` ~1/min for non-Marketplace apps (2025) | `MESSAGE_CONTENT` + persistent WS hosting                          | channel attention model + Entra/AAD identity tangle             | per-tenant realm URL + mandatory topic on every send |

## Per-network feature matrix — issue trackers + code-collab

| Concern                | GitHub                                             | GitLab                                         | JIRA Cloud                                          | Linear                                              | Plane (OSS)                         | Gitea/Forgejo                        |
| ---------------------- | -------------------------------------------------- | ---------------------------------------------- | --------------------------------------------------- | --------------------------------------------------- | ----------------------------------- | ------------------------------------ |
| ConversationUnit       | BoundedThread                                      | BoundedThread                                  | BoundedThread                                       | BoundedThread                                       | BoundedThread                       | BoundedThread                        |
| Org-level entity       | installation (org/user account)                    | group (top-level + subgroups)                  | Cloud site                                          | workspace                                           | workspace                           | org/user account                     |
| Project-level entity   | repo (`repository.id`)                             | project (`project_id`)                         | project (`projectKey`)                              | team                                                | project                             | repo                                 |
| Per-tenant base URL    | no (GHES: yes)                                     | yes (self-hosted dominant)                     | yes (`<tenant>.atlassian.net`)                      | no                                                  | yes (self-hosted)                   | yes (mandatory)                      |
| Default transport      | push-webhook                                       | push-webhook (group-level)                     | push-webhook                                        | push-webhook                                        | push-webhook                        | push-webhook                         |
| BodyFormat             | Markdown (GFM)                                     | Markdown                                       | Adf                                                 | Markdown                                            | TipTapJson                          | Markdown                             |
| MentionResolution      | StringMatch                                        | StringMatch                                    | StructuredBodyNode (ADF mention)                    | EventDriven (`AppUserNotification`)                 | StructuredBodyNode (TipTap mention) | StringMatch                          |
| InstallationAuthModel  | GitHubAppLike                                      | OAuthWithRefresh + GroupAccessToken            | ConnectJwt or ForgeRemote                           | OAuthWithRefresh                                    | LongLivedToken                      | OAuthWithRefresh                     |
| WebhookSignatureScheme | HmacSha256 (`X-Hub-Signature-256`)                 | HmacSha256 (`webhook-signature`)               | ConnectJwt                                          | HmacSha256 (`Linear-Signature`) + IpAllowlist       | HmacSha256 (`X-Plane-Signature`)    | HmacSha256 (`X-Gitea-Signature`)     |
| Delivery dedup header  | `X-GitHub-Delivery`                                | `webhook-id`                                   | (event id in body)                                  | `Linear-Delivery`                                   | `X-Plane-Delivery`                  | (X-Gitea-Delivery)                   |
| Native thread fetch    | GraphQL `repository.issueOrPullRequest`            | REST `/projects/{id}/issues/{iid}/discussions` | REST v3 `issue?expand=…` + `/comment`               | GraphQL `issue(id) { comments { nodes } }`          | REST `expand=issue_comments`        | REST `/issues/{n}` + comments        |
| Native search          | `/search/issues`                                   | `/search?scope=issues`                         | JQL                                                 | GraphQL `issues(filter:)`                           | `/issues?filter=`                   | `/repos/{}/issues/search`            |
| Outbound rate limit    | 5000-15000 req/hr/install + secondary abuse        | per-instance configurable                      | per-app + per-tenant                                | 5k req/hr + 2M complexity pts/hr                    | 60 req/min                          | per-instance configurable            |
| Notable Rust crate     | **`octocrab`** (mature)                            | none mature — roll trait                       | none mature — roll trait                            | none mature — roll trait                            | none mature — roll trait            | none mature (GitHub-shape adaptable) |
| Biggest gotcha         | secondary "abuse" rate limits (silent, hours-long) | tier-gated GAT on gitlab.com (Premium+)        | ADF instead of Markdown + Forge runtime constraints | 10-second agent-thought deadline on Linear sessions | pre-1.0 API (breaking changes)      | per-tenant version drift             |

| Concern                | Bitbucket Cloud                | Confluence Cloud               | Shortcut                                | Asana                      | ClickUp                    | Monday            | Azure DevOps Boards                       | YouTrack          | Notion                                 | Trello                        |
| ---------------------- | ------------------------------ | ------------------------------ | --------------------------------------- | -------------------------- | -------------------------- | ----------------- | ----------------------------------------- | ----------------- | -------------------------------------- | ----------------------------- |
| ConversationUnit       | BoundedThread                  | BoundedThread                  | BoundedThread                           | BoundedThread              | BoundedThread              | BoundedThread     | BoundedThread                             | BoundedThread     | BoundedThread (page comments)          | BoundedThread (thin)          |
| Per-tenant base URL    | no                             | yes (`<tenant>.atlassian.net`) | no                                      | no                         | no                         | no                | yes (org subdomain; Server: instance URL) | yes (Server)      | no                                     | no                            |
| BodyFormat             | Markdown                       | Adf                            | Markdown                                | Markdown                   | Markdown                   | Markdown (`body`) | AzureDevOpsHtml                           | Markdown          | TipTapJson                             | Markdown                      |
| MentionResolution      | StringMatch                    | StructuredBodyNode             | StringMatch (on `member_mention_ids[]`) | StringMatch                | StringMatch                | StringMatch       | StructuredBodyNode (`data-vss-mention`)   | StringMatch       | StructuredBodyNode (rich-text mention) | StringMatch                   |
| InstallationAuthModel  | OAuthWithRefresh               | ConnectJwt or ForgeRemote      | LongLivedToken (API token)              | OAuthWithRefresh           | OAuthWithRefresh           | OAuthWithRefresh  | OAuthWithRefresh (Entra)                  | OAuthWithRefresh  | OAuthWithRefresh                       | OAuthWithRefresh              |
| WebhookSignatureScheme | HmacSha256 (`X-Hub-Signature`) | ConnectJwt                     | HmacSha256 (`Payload-Signature`)        | (Asana request validation) | HmacSha256 (`X-Signature`) | JwtBearer         | basic-auth or shared secret               | SharedSecretToken | SharedSecretToken (verification token) | HmacSha1 (`x-trello-webhook`) |
| Verdict                | clean fit                      | fit (pages-as-threads stretch) | fit + action-batch unwrap               | clean fit                  | clean fit                  | clean fit         | clean fit                                 | clean fit         | fit-with-caveats                       | fit-with-caveats              |

**Priority ranking for shipping order** (after Telegram/Slack/Discord/Teams/Zulip chat):

1. **v1** (highest market share + cleanest fit): GitHub, JIRA Cloud, Linear.
2. **v2**: GitLab, Azure DevOps Boards, Gitea/Forgejo, Asana.
3. **v3+**: Bitbucket, Confluence, Shortcut, ClickUp, Plane, YouTrack, Monday.
4. **Defer/contrib**: Notion (knowledge-base, not tracker), Trello (thin), Height (platform viability risk).

## Forward-look: when Slack / Discord / Teams / Zulip / GitHub / JIRA / Linear / ... land

The shape of each new adapter implementation is uniform regardless of
whether the network is a chat platform or an issue tracker:

1. New crate (or sub-module under `crates/ah-bot-manager/src/adapters/`)
   exposes a `<Network>ApiClient`, structured the same way as
   `TelegramApiClient` (a thin trait + Real + Mock impls).
2. New `ConversationalChannel` impl wires
   `InboundMessage`/`OutboundMessage`/`BoundedThread`/`OrgInstall` to
   the network's API shape, declares all the per-adapter enums
   (`ConversationUnit`, `BodyFormat`, `MentionResolution`,
   `InstallationAuthModel`, `WebhookSignatureScheme`, `IdNamespace`,
   `recommended_inbound_transport`, `attention_capability`), and
   implements the onboarding-strategy producer.
3. Schema needs no new tables — `chat_user_bindings.channel_type`,
   `chat_org_installs.channel_type`, `chat_room_bindings.channel_type`,
   `chat_project_bindings.channel_type` all extend by the new value.
4. `OrgInstallSupervisor` picks up the new transport class for the
   network's default transport (long-poll / webhook / gateway WS).
5. Admin surface (set bot name / commands / privacy / OAuth scope
   updates / manifest version bumps / Forge descriptor publish / etc.)
   lands per-network on a separate `<Network>AdminClient` trait.
6. CLI's `ah manager join <network>` and WebUI's "Connect" button work
   without code changes — they consume the abstract `OnboardingStrategy`
   the adapter returns.
7. Optional per-network milestone files live alongside this routing
   spec; the Telegram-Chat initiative is the template
   (`Telegram-Chat.milestones.org`).

**For thread-style adapters (issue trackers / code-collab) specifically:**

- The dispatcher's group-attention classifier becomes trivial — every
  inbound webhook is one invocation candidate; no buffering loop.
- The agent's context is filled via `ConversationalChannel::fetch_thread()`
  before the LLM invocation; this is one GraphQL/REST round-trip per
  message in the common case.
- Outbound is `ConversationalChannel::send()` with the thread reference
  carried through `OutboundMessage::thread_context` — adapters route
  this to "POST a comment on this issue" rather than "post a message
  in this room".
- `chat_project_bindings` is the primary lookup; `chat_room_bindings`
  is reserved for per-thread overrides (e.g., one issue routed to a
  different workspace than the rest of the repo).

No part of this requires the dispatcher / message store / session
machinery to change. The trait abstractions absorb every networked
variant uniformly.

## Cross-references

- [Telegram-Chat.milestones.org](../milestones/Telegram-Chat.milestones.org) — the
  initiative that ships the first concrete chat channel.
- [Communication-Channels.md](Communication-Channels.md) — the broader
  `CommunicationChannel` trait this builds on.
- [Manager-Agent.md](Manager-Agent.md) — the manager agent role the
  personal-assistant variant inherits from.
- [CLI.md](CLI.md) — the `ah manager` command surface.
- [WebUI-PRD.md](WebUI-PRD.md) — the account menu's chat-channels presence (to be built into the hamburger menu)
  surface + the workspace-settings chat-room connect surface.
- [Multi-Participant-Sessions.md](Multi-Participant-Sessions.md) — how a resolved
  channel sender becomes an attributed `ChannelParticipant` when its message is
  delivered into an agent session (buffered ambient messages render as attributed
  lines; trust follows the RBAC mapping).

## Conversation dispatch

✓ (Workspace and Execution Profiles WA5) An inbound chat message that the
dispatcher routes to an agent becomes an ordinary **task created through
[admission](Execution-Profiles.md#admission)**. The handler that used to start
an agent process per message (`RealAgentHandler`: `claude --print`,
`codex --prompt` in the registration's workspace, no task, no contract) is
gone; `ah_rest_server::conversation_dispatch::ConversationTaskHandler`
replaces it wherever a channel registration names an agent or an execution
profile (the per-bot workers of the bot supervisor, and the legacy
single-dispatcher path). The dispatcher's routing, binding resolution,
attention model and RBAC are unchanged and run first.

- **Settings come only from authenticated configuration.** A channel
  registration (its `channels` row, set through the channel API) carries the
  launch settings: `execution_profile` (an
  [execution profile](Execution-Profiles.md) name), or the legacy `agent`,
  `model` and `workspace` (run in place), and `approval` (`autonomous`, the
  default, or `draft`). A per-bot worker's registration names its row
  (`channel_row_id`), which is re-read at every launch, so a change through
  the channel API applies to the next message. The message text is the task's
  prompt and nothing else: text naming a profile, tenant, credential or
  permission changes nothing in the contract, and the tenant is the one the
  dispatcher resolved from the sender's binding.
- **Channel identity.** A dispatch belongs to the channel that received the
  message: its `channels` row id, or the channel type of a registration that
  has no row (`channelId`). Two bots of one organization may sit in the same
  chat (per-team branded bots, a platform bot beside them); each records,
  orders and answers only its own dispatches, through itself, and an
  interrupted dispatch is relaunched under its own channel's registration,
  read in its organization.
- **Admission.** Caller `conversation`, reference
  `<channel type>/<conversation>/<message>`, the channel as the launch's
  binding (`conversation:<channel-id>`: each bot has its own
  [budget ledger](Execution-Profiles.md#binding-budgets), which must admit
  it), and
  the dispatch as the idempotency key. A refusal is posted as the reply.
- **Durable dispatch state** (`conversation_dispatches`): one row per message,
  keyed by the message's identity on its network (`msg:<platform message id>`,
  or a digest of sender, time and text), at the next position (`seq`) of its
  conversation as its channel sees it. A redelivered webhook or a re-polled
  update finds its dispatch and launches nothing; a dispatch interrupted
  before its task was
  recorded is launched again under the same idempotency key, which recovers
  the task when it was created.
- **Output ordering.** A delivery loop beside each dispatcher posts a
  conversation's replies in `seq` order: a reply waits until every earlier
  dispatch of its conversation is delivered or rejected. A task's reply is its
  sessions' agent text, read once every session has finished (child sessions'
  output is their parent's input, not the reply).
- **Draft approval.** Under `approval = "draft"` a finished reply is held as a
  `draft` until it is approved or rejected
  (`POST /api/v1/conversation-dispatches/{id}/approve|reject`, organization
  owner or operator); a rejected draft sends nothing and no longer holds the
  conversation back.
- **Outbound receipts.** A delivery is recorded once: the reply's outbound
  `channel_messages` row is the receipt (`outboundMessageId`, `deliveredAt`),
  and the transition to `delivered` is conditional on the state it leaves.
  The reply is posted before its receipt is recorded, so a crash between the
  two can post it again (at least once); a reply the network refuses is not
  recorded and is retried on the next pass.

_Approved 2026-12-18 by ZK (journaled sessions)._ **A binding that targets a journaled
session.** A channel registration may name a [journaled session](Journaled-Sessions.md#how-users-reach-a-journaled-session)'s
handle (`target`) in place of an execution profile. Its dispatch then creates no
task: it delivers the message as a turn with the session prompt route, addressed
to the conversation's session id. A chat-style unit goes to the session's main
conversation, and a thread-style unit to a conversation of its own. The owning
server's turn router answers it, and the reply the delivery loop posts is the
serving fork's answer. Everything else above holds: the dispatch row, `seq`
ordering, draft approval, receipts and the rule that the message text changes
nothing in the launch. The Manager's main conversation is reached this way.

All of it is read back from the database on every pass, so ordering, pending
drafts and receipts carry over a server restart. Limits: a delivery loop
serves its dispatcher's organization and every organization it dispatched for
since it started, so after a restart a platform bot resumes delivering a
binding-resolved tenant's replies when that tenant's next message arrives.
✓ (Acquisition Gaps AQ1) Email dispatches through this same path: the
production email dispatcher's inner dispatcher
(`ah_rest_server::email_agent_threads::ConversationEmailDispatcher`) hands each
message to `ConversationTaskHandler`, under the launch settings of the
mailbox's `channels` row, and a delivery per mailbox replies by email, threaded
under the message it answers. A reply to a thread an agent started
([Communication-Channels.md EML-AREQ1](Communication-Channels.md#eml-areq1-a-reply-to-a-thread-an-agent-started-reaches-that-agent-statusapproved))
is matched by `In-Reply-To` / `References` and not by the sender's address, and
admitted only when its DKIM signature verifies. A thread an agent session owns
delivers the reply to that session itself, through the durable session
delivery the REST prompt endpoint uses (pushed to it when it runs, after a
resume when it has stopped; keyed by the reply's `Message-ID`, so a
redelivered message reaches the session once). Only when the session cannot
receive it (it is gone, belongs to another organization, no controller reaches
it, or its resume failed and it is still dormant) is a new task of the
thread's conversation started, whose prompt carries the thread so far.
Replies to a thread owned by an agent name or a task, and mail from bound
senders, are tasks of the conversation.

✓ (Acquisition Gaps AQ3) An agent starts a thread of its own with an address
that has no binding
([Communication-Channels.md EML-AREQ2](Communication-Channels.md#eml-areq2-an-agent-can-start-a-thread-with-a-new-address-statusapproved)),
from an Email Channel mailbox, including an organization's own IMAP/SMTP
install (`ah_rest_server::email_first_message`). The agent tool is
`ah agent send-email`; the REST calls are `POST /api/v1/email/outbound` (start),
`GET /api/v1/email/outbound/{id}` (status) and
`POST /api/v1/email/outbound/{id}/deliver` (send once approved). Starting a
message raises an approval request (`publication.approve`) that carries the
exact recipient, subject and text, and that a session's capability grant can
cover ([Interactive-Login-Requests.md APR-AREQ4](Interactive-Login-Requests.md#approval-requests-and-session-capabilities-apr-areq1apr-areq5)).
Nothing leaves the mailbox until the request is approved: the server then sends
the _approved_ text (the person's edit, if any) to the stored recipient, once,
through `AgentThreads::send`, so the message is recorded as above (its
`Message-ID`, thread and owner) and a reply is matched to the thread. A
rejected, expired or withdrawn request sends nothing and the agent reads the
reason. A message rendered from an approved template takes its subject from the
template too (`MessageTemplate.subject`), so that a template-limited grant never
covers words the agent wrote; a template without a subject cannot be sent as an
email. The recipient is one plain ASCII address (no display name, no list, no
control character), the subject one bounded line and the text at most 32 KiB;
the agent's own session, and only it, may own the thread and spend its grants.
A hard bounce (an RFC 3464 delivery status notification with a status of class
5, [RFC 3464](https://www.rfc-editor.org/rfc/rfc3464),
[RFC 3463 § 3.2](https://www.rfc-editor.org/rfc/rfc3463#section-3.2)) or an
abuse complaint ([RFC 5965](https://www.rfc-editor.org/rfc/rfc5965)) that
arrives at the mailbox for an address the organization wrote to suppresses that
address for the organization (`email_suppressions`): a later send to it, whether
a first message, a reply or one approved before the bounce, is refused before
any SMTP traffic. A soft bounce (class 4, a persistent transient failure) and a
report naming an address the organization never wrote to suppress nothing.
A report is trusted only when it is tied to the organization's own mail: its
DKIM signature must not have failed
([RFC 6376](https://www.rfc-editor.org/rfc/rfc6376); an MTA's report is
normally unsigned, so a pass is not required), and it must name the original
`Message-ID` of a message the mailbox sent to the failed address (a DSN returns
the original's headers, RFC 3464; an ARF report identifies it, RFC 5965). The
`Message-ID` is assigned by the send and known to that message's recipients and
the MTAs that carry it, not to a stranger who only knows the address, so a
forged report that names none, or a message sent to someone else, suppresses
nothing. Limit: a co-recipient of the same message can still forge a report for
another recipient; the effect is one suppression.
A person lifts a suppression with `DELETE /api/v1/email/suppressions/{address}`
(`GET /api/v1/email/suppressions` lists them). "Approved counterparties" are
the capability grant's named counterparties; an approved first message does not
add its recipient to any list.

✓ (Acquisition Gaps AQ5) Every thread an agent starts is tracked
([Communication-Channels.md EML-AREQ3](Communication-Channels.md#eml-areq3-every-thread-an-agent-conducts-is-tracked-with-its-next-step-statusapproved);
`ah_rest_server::email_correspondence`, `ah_local_db::EmailThreads`, migration
`20261114000100_email_correspondence`). Sending the first message of a thread
makes its record in `email_threads`: counterparty (the first recipient), subject
and what was asked (the subject until someone sets better), owner, whose turn it
is (`them` after we send, `us` after a reply, `closed` with an outcome of
`quote`, `order`, `refusal`, `no_answer` or `other`), the time and `Message-ID`
of the newest message we sent, and the pending follow-up. A message an agent
sends in a recorded thread puts it back on `them` and reopens a closed one; a
reply to a bound user's chat message is not correspondence and is not tracked.
A reply that passed the mailbox's authentication gate (the gate of EML-AREQ1) is
recorded before it is dispatched: one row of `email_thread_replies` per
`Message-ID` (a redelivery is the same row and changes nothing; a thread keeps at
most 1000), `new` until `POST /api/v1/email/threads/{id}/replies/{messageId}/record`
stores a summary (at most 4000 characters), which moves it to `recorded`. The
state is the row's, so it survives a restart. The reply also puts the thread on
`us`, deletes the thread's pending follow-up task and withdraws a reminder still
waiting on its approval (a reminder approved before the reply is refused at send
time). The routes are `GET /api/v1/email/threads` (`turn`, `needsAttention`,
`limit`), `GET|PATCH /api/v1/email/threads/{id}`, `PUT|DELETE
/api/v1/email/threads/{id}/follow-up` and `POST /api/v1/email/threads/{id}/close`;
the CLI is `ah inbox threads ...` for a person and `ah agent email-thread ...`
for an agent. A person sees every thread of the organization; an agent only the
threads whose owner is its task, one of its task's sessions, or itself, and
another's thread is "not found".

The follow-up of a thread waiting on its counterparty is a one-shot Scheduled
Task ([Scheduled-Tasks.md](Scheduled-Tasks.md), the `at` trigger), set with an
RFC 3339 instant with an explicit offset, in the future and at most 365 days
ahead, and optionally the reminder text the agent prepared (at most 32 KiB; the
server writes a short default from what was asked otherwise). When it fires, the
thread must still name that task and still wait on its counterparty (so a task
that outlived its deletion prepares nothing); the server then raises an approval
request (`publication.approve`) for a message in the thread, to its counterparty,
from its mailbox, under the thread owner's session, so a standing capability
grant of that session covers it exactly as for any other message, and it waits
on a person otherwise. The reminder is the server's own message: when the request
is approved (or a grant with no cancel window covers it) the server sends it once
through `AgentThreads::send`, with `In-Reply-To` and `References` naming the
thread, and tells the owning session not to send it again. A grant's cancel
window ends when the thread (or the approval) is next read. A suppressed
counterparty refuses the reminder and the follow-up's run fails (its owner is
notified). The record the person reads "in the inbox" is `ah inbox threads` and
`GET /api/v1/email/threads?needsAttention=true` (threads on our turn, with a new
reply, first). A thread is not an item of the session-ranked `GET /inbox`: that
order ranks what a stopped or working session waits on, by its prompt cache
([Inbox-Prioritization.md § Inbox Items](Inbox-Prioritization.md#inbox-items)),
and a thread has no session waiting; the reminder it prepares is an approval
request, which is such an item.

<a id="the-conversation-kind-router"></a>

## The conversation-kind router

Decided (operator, 2026-11-18; the details below decided 2026-11-19). The operator: "By default the messages sent
to the new conversation input box are first router through the simple cheap
model that decides whether this is a manager conversation or a web chat (this is
already specified I think, with the trigger words that can force a mode, etc)."

No spec defined this router or its trigger words before 2026-11-18. The nearest
existing rules are the launcher's explicit Task/Chat switch and its prompt
sigils ([Slint-Tier1-Launcher-PRD.md → Prompt Sigils](Slint-Tier1-Launcher-PRD.md#prompt-sigils)),
the voice leader keyword that sends speech to the Manager
([Slint-Tier1-Launcher-PRD.md → Always-On Leader Keyword](Slint-Tier1-Launcher-PRD.md#always-on-leader-keyword)),
and this spec's group-chat commands (`/ask`, `/work`, `/status`;
[Group attention model](#group-attention-model)), which decide whether to invoke,
not where. This section owns the router; the WebUI and TUI input boxes that use it
are [WebUI-PRD.md → WHOME-AREQ5](WebUI-PRD.md#whome-areq5-messages-go-through-the-router-unless-a-mode-is-forced)
and [TUI-PRD.md → Home](TUI-PRD.md#home-the-conversation-layout).

### CKR-AREQ1: One routing call sends a new conversation to the Manager or to web chat

_Approved 2026-12-08 by ZK (CKR-AREQ1 one-shot router v2)._

A message sent from a new-conversation input with **Send to: Auto** is classified by one routing
call: **Manager conversation** (anything about the workspace, its repositories, sessions, plans or
the fleet, or that asks for work to be done) or **web chat** (a self-contained question for a web
chat service, run as `ah ask` / [`ah chat`](CLI/chat.md#ah-chat) runs it). The call sees the
message and a fixed list of the workspace's repository and active branch names, nothing else, and
answers `{destination: manager | web_chat, reason}` within `[router] timeout` (2 seconds). The
destination and its reason are recorded on the new conversation and shown with it. The `manager`
destination starts a new Manager conversation, never the
[main conversation](Manager-Agent.md#the-main-conversation). _Approved 2026-12-11 by ZK (FM27 Manager conversations)._

**How the call is made.** The routing call is always a one-shot launch of the user's agent
harness (`[router] agent`, default the user's default agent) on the routing model
(`[router] model`, default that agent's `fast` tier), as [Auxiliary-LLM-Calls.md](Auxiliary-LLM-Calls.md)
describes (operator, 2026-12-08). When `[router] llm-provider` names an `[[llm-provider]]` entry
(its URL, its type, `openai` or `anthropic`, as `api-style`, and its key reference), that entry is
passed to the LLM API proxy as the launch's upstream, and the agent is told to use the proxy, which
reaches the provider. Agent Harbor never calls the endpoint itself (operator, 2026-12-09). The
launch runs on the client that sends the message or its local daemon; the server that holds the
conversation makes no call and records the destination only.

**When the call fails.** A timeout, an answer that does not match the schema, or any failure of
the call leaves the message as a **draft conversation**: nothing is sent to the Manager or to web
chat. The user gets an error notification
([Notification-Routing.md](Notification-Routing.md#notification-data-model), `expect_response`,
a `Selection`) naming the failure, with the choices **Send to Manager**, **Send to web chat** and
**Troubleshoot with Agent**. The first two send the draft there. **Troubleshoot with Agent**
creates a task ([REST-Service/API.md → Create Task / Session](REST-Service/API.md#create-task--session))
whose prompt holds the failure, the `[router]` configuration with its secrets redacted, and links
to this section and Configuration.md § `[router]`; the draft stays until the user sends or
discards it (operator, 2026-12-08).

### CKR-AREQ2: Trigger words force a mode

A trigger word at the very start of the message skips the router. The operator
said trigger words exist ("with the trigger words that can force a mode") but no
spec named any; the words below were decided on 2026-11-19 (operator, Q16):

| Trigger                                                                                                                  | Forces                                              | Removed from the message                 |
| ------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------- | ---------------------------------------- |
| The Manager's name followed by a comma (the voice leader keyword, `[voice.desktop] leader`, e.g. `Vega,`), or `@manager` | Manager conversation                                | yes                                      |
| A web chat service sigil, `@claude`, `@chatgpt`, `@gemini`, `@grok` (as in the launcher's Chat mode), or `@chat`         | Web chat (to that service, or the default services) | the sigil stays as the launcher keeps it |

A trigger word is matched only as the first token, exactly, so a message that
mentions `@claude` later is not forced. The Advanced Launch Task dialog's **Send
to** choice ([WebUI-PRD.md → WHOME-AREQ4](WebUI-PRD.md#whome-areq4-the-input-names-no-model-or-repository-settings-open-the-advanced-launch-task-dialog))
overrides both the router and the trigger words.

### CKR-AREQ3: The router never decides anything but the destination

The router picks a destination and nothing else: no workspace, account,
profile, model or permission comes from its answer or from the message text,
as for every conversation dispatch ([Conversation dispatch](#conversation-dispatch)).
Its calls are counted against the user's usage like any request and are listed
in the LLM request viewer. Chat networks keep their own routing (§ Two routing
modes); the router serves the WebUI's and the TUI's new-conversation inputs, and
the launcher when it adds an Auto mode.

## Planned Changes: Shared Processing Execution Profile

✓ Chat conversations reference [Execution Profiles](Execution-Profiles.md)
for launch settings and admission ("Conversation dispatch" above). ☐ Email and
issue-handler bindings follow. Keep install/sender identity, attention,
context, reply destination, ordering, and session reuse here. Profile
selection never comes from incoming message text; shared webhook delivery uses
one receipt and launcher. Persist active contract revisions across reuse and
require explicit migration for changes.
