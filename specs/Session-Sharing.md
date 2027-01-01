---
title: Session Sharing
status: Draft
last_updated: 2026-11-25
---

# Session Sharing

## Overview

Session Sharing lets an Agent Harbor user grant other people access to one of
their sessions through a **permalink URL**. Access comes in three forms, a ladder
of increasing authority:

1. **Read-only sharing** — a viewer watches a session, either **live** (streaming
   as the agent works) or **completed** (replaying the recorded history). The
   viewer sees the activity timeline, file diffs, and outputs but cannot influence
   the run.
2. **Moderated driving (suggest-and-approve)** — an invited participant (a person
   _or_ an advisor agent) **proposes** messages that land in an approval queue; an
   authorized driver approves, edits-and-approves, or dismisses each before it
   reaches the agent. The approver may itself be an automated policy. This is the
   safe default for a wide or lower-trust audience.
3. **Collaborative driving** — an invited person **co-drives** a live session:
   they can send messages/instructions to the agent directly, delivered as an
   attributed [participant](Multi-Participant-Sessions.md) alongside the owner and
   the Manager.

Who may occupy which rung is not a free choice: it is bounded by the participant's
authority in [organizational context](Organizational-Context.md) — the same
role/grant model that governs which humans may steer agents everywhere in Agent
Harbor (see [Access Control](#access-control)).

All are activated from a **Share** control in the WebUI top bar, whose menu lets
the owner pick the sharing mode and mint (or revoke) the permalink. Access is
mediated by a **session-scoped capability token** so that a person who is not a
member of the owner's organization can nonetheless reach exactly that one session at
exactly the granted scope.

**Session Sharing is a capability of the open-source Agent Harbor server, not a
platform-only feature.** The share modes, permalink resolution, capability tokens,
and the viewer / co-driving / moderated-driving runtimes are all part of the AGPL
server that already serves the WebUI and the session event stream — so a self-hosted
server shares its own sessions, under its own domain, out of the box. The hosted
[commercial platform](Platform-Commercial.md) adds the managed multi-tenant domain,
internet-scale access for people outside your organization, billing / metering and
entitlement, and the enterprise policy controls (enforced SSO, tenant-wide share
policy). The open-core split and the **custom-domain configuration** a self-hosted
server needs are in [Deployment](#deployment-oss-server-and-the-hosted-platform).

This spec defines the sharing modes, the top-bar surface, the permalink and token
model, the viewer and co-driving runtimes, the access-control policy, and the
deployment split. It builds the co-driving experience on [Multi-Participant
Sessions](Multi-Participant-Sessions.md) and the read-only experience on the
existing session event stream and [AHR](Session-Lifecycle.md) recording.

## Goals

- Let an owner share a session by URL in **one gesture**, choosing read-only vs
  collaborative and live vs completed.
- Serve a **permalink** that resolves to the right view and survives session
  resume, [OS migration](Session-Leadership-Migration.md), and the live→completed
  transition (the same link keeps working after the run finishes).
- Grant access to **non-members** safely via a revocable, scoped, optionally
  expiring capability token — without adding them to the organization.
- Make co-driving **legible to the agent**: every co-driver is an attributed
  participant, announced on arrival, and framed per the tenant's trust policy.
- Keep the owner in control: **live participant list, revoke, downgrade, and
  audit** of who viewed or drove the session.
- Reuse existing primitives — SSE event streaming with durable replay cursors, AHR
  replay, the invitation/enrollment token machinery, and platform RBAC — rather
  than inventing parallel mechanisms.

## Non-Goals

- Sharing the workspace **branch / filesystem snapshot** for cross-machine code
  access — that is the distinct existing "Share this task" flow (`POST
/api/v1/agentharborfs/share`); see [Relationship to branch/snapshot
  sharing](#relationship-to-branchsnapshot-sharing). The Share menu surfaces both,
  but they are different capabilities.
- The multi-participant delivery/prompt-engineering model — owned by
  [Multi-Participant Sessions](Multi-Participant-Sessions.md).
- Embedding a session inside a third-party website — owned by [Third-Party Web
  Integration](../platform/specs/Third-Party-Web-Integration.md); Session
  Sharing may reuse its origin-isolation patterns for anonymous viewers but is a
  first-party feature.
- Org/tenant membership management and SSO — owned by [Platform Hosted Front Door
  and Identity](../platform/specs/Platform-Hosted-Front-Door-and-Identity.md).

## Sharing Modes

| Mode                 | Session state       | Grantee can                                                                                                              | Built on                                                                         |
| -------------------- | ------------------- | ------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------- |
| **View (live)**      | Live                | Watch the timeline/diffs stream in real time; replay from the start via the durable cursor                               | SSE `GET /api/v1/sessions/{id}/events?after=` + AHR                              |
| **View (completed)** | Dormant/ended       | Replay the full recorded session, scrub the timeline, browse diffs/snapshots                                             | AHR replay + `/sessions/{id}/conversation`, `/diff`, `/snapshots`                |
| **Suggest**          | Live                | Everything View can, **plus** compose messages that go to an authorized driver's approval queue rather than to the agent | [Moderated Driving](#moderated-driving-suggest-and-approve)                      |
| **Drive**            | Live (or resumable) | Everything View can, **plus** send attributed messages to the agent                                                      | [Multi-Participant Sessions](Multi-Participant-Sessions.md) + `Session::deliver` |

A grantee whose role in the organization only reads (`viewer`, `billing_admin`)
can View; Suggest and Drive need another role
([Organizations and Teams](Organizations-and-Teams.md#roles-that-only-read)).

A single permalink is minted for a chosen mode. **View** and **completed** are the
same link before and after the run ends: while the session is live it streams;
once it ends it serves the recording. A **Drive** link implies View, and a
**Suggest** link implies View; a **Drive** link also carries the authority to
approve suggestions. If the session is dormant when a co-driver sends (or an
approver approves) a message, delivery resumes it through the standard
[`Session::deliver`](Session-Lifecycle.md#unified-delivery) path (subject to the
owner's policy — see [Access Control](#access-control)).

The three write-capable postures form a ladder — **Suggest** (propose, someone
else approves) → **Drive** (send directly) → **Owner** (send, plus approve and
govern others). Moderated driving (Suggest) is the safe default for wider or
lower-trust audiences: contributors can help without any of them being able to
steer the agent unilaterally.

## The Share Control (WebUI Top Bar)

The Share control lives in the **Task Details header**, on the breadcrumb/top-bar
row that already carries the [live-agents pill and Manager
chevron](WebUI-PRD.md#active-agents-row--manager-popup). It is a labelled **Share**
button; the task title remains the sole flex-shrinking element, so Share stays at
its natural width when the bar is narrow.

Clicking Share opens a menu:

- **Share mode** — a segmented choice: **View only**, **Can suggest**, or **Can
  drive**. **Can suggest** grants moderated driving (proposals go to an approval
  queue; see [Moderated Driving](#moderated-driving-suggest-and-approve)). When the
  viewed session is already completed, only **View only** is offered (with a "the
  run has ended — viewers replay the recording" note).
- **Who can open the link** — a scope choice gated by the tenant's policy (see
  [Access Control](#access-control)): _Anyone with the link_,
  _Signed-in users_, or _People in {org}_.
- **Expiry** — a TTL selector (a slider consistent with the existing task-share
  dialog): _1 hour / 24 hours / 7 days / no expiry_.
- **Copy link** — mints the permalink (if not already minted for this
  mode+scope+TTL) and copies it to the clipboard.
- **Manage** — expands the **participants & links** panel: active links with their
  mode/scope/expiry, a per-link **Revoke**, and the live **participant list**
  (who is currently viewing, suggesting, or driving) with a per-participant
  **Remove** and, per role, **Downgrade to suggest / view**. When any suggest link
  is active the panel also surfaces the **pending-suggestions** count and who the
  authorized approver(s) are.

The control shows a small **badge** when any active share exists (e.g. a count of
current viewers), so the owner always knows a session is shared. A per-scope
confirmation is required the first time an owner mints an _Anyone with the link_
share, because that publishes session content beyond the organization.

## Sharing from the CLI and TUI

The Share control is not WebUI-only. The same mint / list / revoke operations —
against the same [REST surface](#rest-surface) and the same
[origin resolution](#deployment-oss-server-and-the-hosted-platform) — are exposed
from the CLI and the terminal UI, so a session started or watched from a terminal
can be shared without opening the browser.

### CLI — `ah session share`

`ah session share` mints, lists, and revokes shares for a session and prints the
resulting **permalink** to stdout (see [CLI.md](CLI.md#ah-session-share)
for the full signature). It maps one-to-one onto the WebUI menu:

- `ah session share <SESSION_ID> [--mode view|suggest|drive] [--scope
anyone-with-link|signed-in|org-members] [--ttl <duration>] [--copy]` mints (or
  reuses) a share for that mode+scope+TTL and prints its permalink. `--mode`
  mirrors the segmented **Share mode** choice (`suggest` = moderated driving);
  `--scope` mirrors **Who can open the link** and is gated by the same tenant
  policy (a scope broader than `sharing.max-scope` is refused with the same audited
  `403`); `--ttl` mirrors **Expiry**; `--copy` additionally places the permalink on
  the clipboard where a clipboard is available. Minting an _anyone-with-link_ share
  requires `--yes` (or an interactive confirmation), matching the WebUI's per-scope
  first-time confirmation.
- `ah session share list <SESSION_ID>` prints the active links (mode, scope,
  expiry, current participant counts) — the **Manage** panel's link list.
- ☐ `ah session share set-scope <SESSION_ID> --link <LINK_ID> --scope <scope>`
  changes who can open a live link
  ([Hosted storage and resolution](#hosted-storage-and-resolution)).
- `ah session share revoke <SESSION_ID> --link <LINK_ID>` (or `--all`) revokes,
  matching the per-link **Revoke**.

The command resolves the permalink origin from the server's `service-base-url` /
`sharing.share-base-url` exactly as the WebUI does, so a self-hosted server prints
links under its own domain. `--remote-server <URL>` targets a non-default server as
with the other `ah session` verbs.

### CLI/TUI — `ah session join`

`ah session join <TARGET>` is the liberal front door for _opening_ a share (the
receiving counterpart to `ah session share`, see
[CLI.md](CLI.md#ah-session-join)). It accepts every form a link can take and
figures out what to do:

- a full WebUI **permalink** — `https://<host>/s/<session_id>?st=<token>` — pasted
  straight from a browser or chat;
- an **`agent-harbor://shared/<session_id>?st=<token>[&host=<origin>]`** deep-link
  (the [URL scheme](Handling-AH-URL-Scheme.md), also the target `ah open`
  hands off — see below), where the optional `host=` names the origin to reach a
  cross-machine share at;
- a **bare local session id or name** (`ah session join my-session`), resolved
  local-first; and
- a **bare `<session_id>` with an explicit `--token <tok> --server <URL>`**, for
  reaching a share whose link you do not have in full.

**`join` is for shares; `attach` is for your own fleet.** The two commands run
the same follower runtime and differ only in _how authority is established_.
`ah session join` answers "someone sent me a link" — the authority is a
capability token, the grantee may be outside the organization, and the mode
(view / suggest / drive) is whatever the link grants. `ah session attach`
answers "this is my session, on one of my machines" — the authority is the
caller's ordinary org-context access, resolved through the
`executor.attach_terminal` permission, and the server mediates the terminal over
the target executor's enrollment channel
([CLI.md](CLI.md#ah-session-attach),
[Executor-Enrollment.md §6.3](Executor-Enrollment.md#63-service-definition-pattern)).
Neither is a special case of the other, and neither requires the target machine
to be reachable inbound.

**Local-first resolution.** A bare id/name with no token is treated as a local
session and dispatched down the exact same path as `ah session view <ID>` (the
live in-process follower over the recorder session socket) — joining a local
session is identical to viewing it. Only a permalink, an `agent-harbor://shared`
link, or an explicit `--token` routes to the **remote-share** path, which resolves
the [capability token](#permalink-and-token-model) to its scoped descriptor and
streams the session's live/replay events over the auth-free `/s/<id>?st=` route.

**Mode → affordance.** The effective capability is the mode the server resolves
_after_ intersecting the link's granted mode with the joiner's org-context
authority (see [Access Control](#access-control)); the terminal maps it to an
affordance:

- **view** — read-only. A passive "viewing …" banner, no composer; the `st` token
  is the sole authorization for the stream and no identity headers ride the SSE
  route.
- **suggest** — the composer is enabled and each composed prompt is **enqueued as a
  proposal** into the approval queue (`POST .../suggestions`); it is delivered to
  the agent only after the owner approves (moderated driving, [M9](#access-control)).
- **drive** — the joiner **registers on the live roster** (a join announcement is
  emitted) and each composed prompt **steers the agent directly**, attributed
  `[from: <user> (guest)]` (collaborative driving, [M8](#access-control)).
  When the join came from a link through the operating system's URL handler
  or `ah open` (the `os` origin of [Intents.md](Intents.md#origins)), the
  joiner asks first: after resolving the descriptor and before it registers
  on the roster or enables the composer, it shows a confirmation in Agent
  Harbor's own UI naming the session (its description and id), the
  `drive` grant, the server origin and where the link came from. It joins
  only when the user confirms; "Join read-only" joins with `view`; cancel or
  the 60-second timeout joins nothing and emits no join announcement
  ([Intents.md § Joining a shared session to drive it](Intents.md#joining-a-shared-session-to-drive-it);
  decided by the operator on 2026-11-25, ☐ not implemented yet). A `drive`
  join typed as `ah session join <link>` is the user's own command and does
  not ask. `view` and `suggest` joins never ask.

`--mode <view|suggest|drive>` is only a hint passed to resolution; the resolved
descriptor is the source of truth and is never overridden upward by the hint.
`--read-only` may only **downgrade** the effective mode to view — it never
upgrades.

**Grantee identity.** `--as <user>` sets the `ah_user_id` that attributes every
steering / proposal action; when omitted the joiner falls back to `$USER`, then a
generated id. In single-user OSS mode this identity is fully authorized out of the
box: `DeploymentMode::SingleUser` never populates a JWT principal, so the
server-side org-context resolver returns the solo default (Owner, every grant) and
a `drive` link drives immediately. Under hosted multi-tenant, authority is resolved
from the authenticated principal plus the workspace's `.ah/org/org.toml` by the
`GranteeResolver` — **not** from any client header — and `effective_capability`
caps under-authorized grantees at `suggest`/`view`
([Organizational-Context](Organizational-Context.md)). In every case resolution is
**executor/broker-side** and the capability **token is the authorization** — a
`view` join needs no bearer credential at all.

### TUI — the Share affordance

The [Agent Activity TUI](Agent-Activity-TUI-PRD.md) — the per-session live view —
carries a **Share** affordance bound to `keys:share-session` (default `Ctrl+Alt+S`),
listed in the `?` help (and, in the live recorder, the command palette) whenever the
viewed session is shareable by the current user. Activating it opens a **Share popup** that mirrors the WebUI menu:
a mode segment (**View only / Can suggest / Can drive**, collapsed to view-only for a
completed session), a policy-gated scope choice, a TTL selector, and **Copy link**,
which mints via `POST /api/v1/sessions/{id}/shares` and yanks the permalink into the
kill ring / system clipboard. A **Manage** page in the same popup lists active links
and the live roster with per-link revoke and per-participant remove/downgrade,
mirroring the WebUI Manage panel. The status bar's shared badge
([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md#segments)) shows a viewer
count while any share is active, matching the WebUI badge. All of this drives the same endpoints and
origin resolution as the CLI and WebUI; only the presentation differs.

## Permalink and Token Model

A permalink identifies a shared session and encodes the capability to open it. The
session itself is addressed by its existing session id, an opaque string compared exactly
(a top-level id or a child id `<parent>.<suffix>`, see
[CLI/session.md § Session id prefixes](CLI/session.md#session-id-prefixes)); the share adds a
**capability token** that authorizes a scope against that id.

```
<share-base-url>/s/<session_id>?st=<share_token>
```

The **origin** is the server's configured base URL, not a hard-coded host — a
self-hosted server serves shares from its own domain (see
[Custom Domains](#custom-domains-and-permalink-base-url)):

- `https://app.agent-harbor.com` on the hosted platform,
- `https://ah.example.com` for a self-hosted server with a custom domain,
- `http://127.0.0.1:<port>` in local single-user mode (links are then only
  reachable on that machine).

- `/s/<session_id>` is a stable, declarative route: the same path resolves to the
  live view while the session runs and the replay after it ends. It survives
  resume and [OS migration](Session-Leadership-Migration.md) because those preserve
  the session id.
- `st=<share_token>` is an opaque, revocable **capability token** bound to
  `(session_id, mode, scope, exp)`. It is not a secret embedded in the session —
  it is a grant record the server can revoke independently of the session,
  consistent with the "URLs are declarative; don't embed standing secrets"
  guidance in [Handling AH URL Scheme](Handling-AH-URL-Scheme.md). Revoking a link
  invalidates its token without affecting the session or other links.
- For _Signed-in users_ / _People in {org}_ scopes, the token authorizes **which
  session** the viewer may reach; **who** they are is still established by normal
  login/SSO, so the audit trail names a real identity. For _Anyone with the link_,
  the token alone authorizes an **anonymous viewer** (drive is never anonymous —
  see below).

The `agent-harbor://` [deep-link scheme](Handling-AH-URL-Scheme.md) gains a
matching form so a shared link opened in a desktop/IDE context routes to the same
view.

### Token record

```
share_grant:
  id            ULID
  session_id    the session id (opaque string)
  tenant_id     the owning tenant
  created_by    ah_user_id (the owner who shared)
  mode          view | suggest | drive
  scope         anyone_with_link | signed_in | org_members
  expires_at    timestamp?         // null = no expiry
  revoked_at    timestamp?
  max_drivers   int?               // concurrency cap for drive links
  approval_policy enum?            // suggest grants: always_human | auto_within_boundary |
                                   //   auto_after_delay — resolved against org-context authority

```

### Hosted storage and resolution

The record is the `share_grants` relation. The token is stored as issued:
it is an opaque, revocable handle to one grant row, not a secret derived from
anything. It is not hashed, and it is compared with plain equality. Access is
split between two operations:

- **Owner operations: mint, list, revoke, and (☐ planned) change scope.** Each runs in its own transaction
  signed for the owning org. In hosted mode `share_grants` is under forced
  row-level security on `org_id`
  ([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#registry)). The
  request role holds SELECT, INSERT and UPDATE on it. Revocation sets
  `revoked_at`, and nothing deletes a grant.

  ☐ **Changing the scope of a live grant** keeps its permalink. Only the owner can
  do it. Narrowing takes effect at once and closes each open view that the new
  scope doesn't admit. Widening to _Anyone with the link_ needs a confirmation
  every time (`--yes` in the CLI), because the link may already have been passed on,
  and no change goes beyond the tenant's maximum scope. Each change is recorded: who made
  it, the old and the new scope, and when. The grant's `scope` is the current one.
  _Design choice, 2026-12-27._

- **Permalink resolution** crosses orgs by design: the grantee may be outside
  the owning org, so there is no org context to sign. It resolves only by the
  permalink's **`(session_id, token)` pair**, and only to a live grant (not
  revoked, not expired in database time). In hosted mode this runs through the
  SECURITY DEFINER resolver
  `share_grant_for_session_token(p_session_id, p_token)`. It is owned by the
  schema-owner role, pins its `search_path`, is
  executable only by the request role, and reads through an owner-only SELECT
  policy. It returns the scoped descriptor (grant id, org, mode, scope,
  expiry, driver cap, approval policy). It never returns the token, the
  creator or the revocation time.

The resolver has **no lookup by token alone and no cross-org listing**. The
request role cannot read another org's grants through the table. The hosted
boot refuses to start if the resolver's ownership, `search_path`, body,
signature or EXECUTE grants drift.

## Read-Only Viewer

The read-only viewer is a **projection of the session event stream**, reusing the
same components the owner's own timeline uses, in a non-interactive shell:

- **Live**: subscribe to `GET /api/v1/sessions/{id}/events?after=<cursor>`; the
  durable cursor replays the session from its start so a late joiner sees the whole
  history and then tails live. File diffs and snapshot browsing use the existing
  `/sessions/{id}/diff`, `/files`, `/snapshots` endpoints, filtered to what the
  scope permits.
- **Completed**: serve the AHR recording — `/sessions/{id}/conversation`, the
  timeline, and diffs — as a replay the viewer can scrub and seek. In the
  WebUI the recording's moments are drawn on the owner's activity strip
  (`ActivityStrip`, [TDP-REQ7](WebUI-Task-Details-Page.md#tdp-req7-the-session-timeline-is-a-discreet-activity-strip-on-the-top-bar)),
  one tick per moment, under the feed (`SharedSessionTimeline`); a click on
  the strip or a moment's "See the agent's screen then" seeks to the moment
  at that time and shows the terminal grid there, with the filesystem
  browse/diff and the read-only snapshot tree. The strip offers no "Fork
  here": a follower starts no branch.

The viewer shell **hides interactive affordances** (no InstructionsCard, no
fork/branch controls, no Manager popup) and shows a **"viewing a shared session"**
banner with the owner's name and the share scope. What a viewer may see is
**content-filtered** by policy: secrets, credential values, and (optionally)
specific tool outputs or file paths can be redacted from a shared view without
affecting the owner's own view (redaction reuses the Delegated-Agent output-filter
and the platform's secret-scrubbing machinery).

## Following a Session: Leader Fast-Path vs Follower RPCs

A session has exactly one **leader**: the machine where it was started. Everyone
else who opens it — a **second connection on the leader's own machine**, or a
**remote shared viewer** — is a **follower**. Leaders and followers reach the
session's history and moments through two deliberately different paths, so that the
common case stays fast and only the remote case pays for indirection. This is the
[Auto-Daemonization](Auto-Daemonization.md) doctrine applied to the session viewer.

**Leader (fast local path).** The agent runs in the user's **real terminal** (not
spawned by a server), and the local daemon owns the authoritative recording
(`recording.ahr` + `events.ahr`). The leader's viewer holds the full
[`TerminalState`](ah-agent-record.md) — the `Data` / `Snapshot` / `Resize` event
stream replayed as in
[`crates/ah-tui/src/replay.rs`](../crates/ah-tui/src/replay.rs) — so
snapshot-moment scrubbing (`navigate_to_previous/next_snapshot` over
`all_snapshots()`) is a local scroll with no round-trip. The leader only **reports**
events to the server; it never asks the server to render its own history.

**Follower (RPC-like path).** A follower does **not** hold the full session history,
so its history- and moment-oriented operations are **RPCs to the server**, which
either answers from **its own aggregated worldview** (the recording streamed
upstream into `AhrEventWriterRegistry`) or **delegates to the session's executor**
(the leader's daemon) over the session-routing / enrollment channel when the
authoritative or still-live state lives there. Concretely, for the native
[`ah session view`](CLI.md#ah-session-view) follower and the read-only viewer:

- The **live terminal** rides the low-latency passthrough follower
  ([`ah_passthrough_protocol`](../crates/ah-passthrough-protocol/src/lib.rs)):
  `PtyData` (live + a backlog window) + `Resize`, forwarded into the grid via
  `feed_pty_bytes`. This is the fast, byte-accurate live view and the input path,
  for a follower who may see the session without redaction (the owner, an `org_members`
  grantee). A grantee whose view is externally redacted never receives `PtyData`
  or backlog bytes ([Access Control](#baseline-enforced-by-the-oss-server)): the
  server feeds the passthrough into its own terminal state and sends that
  grantee the grid, rows and deltas, through the same authorize-and-redact step
  as an external seek.
- The **snapshot-moment index** and **scrubbing** are RPCs, because the passthrough
  carries no `Snapshot` frames and a follower may not hold history back to a given
  moment. The follower lists moments and seeks to one through the existing
  `get_session_timeline` / `create_session_moment` / `seek_session` surface; the
  server returns the moment list and the terminal state (or the event range needed
  to render it) **at** a moment, answering from its recording or delegating to the
  executor.

The **same follower RPC surface serves a second connection to a local session and a
remote shared session** — the only difference is whether the server answers from a
locally-hosted recording or a remote one, and whether it delegates to a co-located
or remote executor. This keeps "connect to a shared session" identical to "open a
second view of my own session," while the leader's own terminal stays on the fast
local path. The [milestones](../milestones/Session-Sharing.milestones.org) M13–M16 build this
follower RPC surface and wire the native viewer's scrubbing onto it.

## Collaborative Driving

A **Drive** link makes each grantee a co-driving
[participant](Multi-Participant-Sessions.md). Opening a drive link (after the
grantee authenticates — drive is never anonymous) adds them to the session
**roster** as a `Collaborator`, which:

1. Emits a **join announcement** into the session so the agent knows a new person
   can now send messages, who invited them, and that their messages are advisory
   alongside the owner's.
2. Renders the co-driver an InstructionsCard; messages they submit are delivered
   via `Session::deliver(msg, from: Collaborator)` and reach the agent with a
   `[from: Bob (guest)]` attribution header (or an untrusted envelope if the tenant
   requires it).
3. Shows all participants a shared **presence** strip (who is here, who is
   typing/driving) derived from the roster.

### Concurrency and turn-taking

Multiple drivers plus the Manager can all target one agent. Because a live agent
consumes input serially, co-driver messages are **queued and delivered in order**
through the same durable inbox `Session::deliver` already uses; each is attributed,
so the agent sees an interleaved but clearly-labelled conversation. The share
carries an optional `max_drivers` cap. A **soft coordination** affordance
(optimistic, not a hard lock) shows when someone else is composing, to discourage
contradictory simultaneous instructions; the model does not impose a hard mutex —
the attribution model and the agent's "prefer the owner / ask when participants
disagree" framing resolve conflicts, and the owner can **Downgrade** or **Remove** a
driver at any time.

### Owner authority

The **Owner** always outranks collaborators. The owner can pause driving (downgrade
a link to view), remove an individual driver, or revoke the link. Removing a person
is durable and covers the whole session: the session's roster records the person,
by the identity their join carried, as removed, and every link of the session
refuses them, at join and on every request, with `participant_removed` until the
owner re-admits them. Revoking a link and removing a person are separate: the
link stays valid for everyone else. A collaborator's
drive grant is bounded by the owner's own access — it can never exceed what the
owner may do to the session, and it ends when the owner's access ends.

## Moderated Driving (Suggest-and-Approve)

Moderated driving is a middle rung between watching and driving: one or more
**authorized drivers** (the owner, or a collaborator the owner granted **Drive**)
retain sole authority to send to the agent, while **Suggest**-grant participants can
**propose** messages that land in an **approval queue**. An approver **approves**
(delivers as-is), **edits-and-approves**, or **dismisses** each proposal; only on
approval is the message delivered to the agent. This lets an owner open a session
to a wide or lower-trust audience — a class, a customer, a candidate, a large team —
and still keep a single hand on the wheel.

### The proposal → approval → deliver pipeline

A suggestion is a **proposal awaiting an approval decision** — the same primitive
Agent Harbor already uses for the [Delegated-Agent draft-approval
workflow](Delegated-Agent-Layer.md#outbound-policy-and-draft-approval-workflow) and
for [automated answering of an agent's
question](Agent-Question-Automation.md). Moderated driving reuses that machinery
rather than adding a parallel one:

1. A suggester submits a proposal. It is **not** delivered to the agent; it is
   recorded as a pending proposal and published to the approver(s) via
   [Notification Routing](Notification-Routing.md) — as an inline card on the task
   and an inbox item, exactly like a draft approval or a human-fallback question.
2. An approver resolves it: **Approve** → deliver verbatim; **Edit & approve** →
   deliver the edited text; **Dismiss** → record the rejection (with an optional
   reason returned to the suggester). Batch approve/dismiss is available when
   proposals pile up. A proposal takes exactly one decision: the first to commit
   moves it from pending to approved or dismissed, and a later decision on it is
   refused as a conflict (`409`) naming the decision that won.
3. On approval, the message is delivered through
   [`Session::deliver`](Session-Lifecycle.md#unified-delivery) with **nested
   attribution** that preserves the originator and names the approver — e.g.
   `[from: Carol (suggested), approved by Alice]` — so the agent and the audit log
   both see who proposed it and who let it through. The decision (its approver,
   the text approved, verbatim or edited) and the message's entry in the
   session's durable inbox are committed in one transaction, with the
   suggestion's id as the inbox entry's idempotency key: a crash leaves either
   an undecided proposal or an approved message that will be delivered, never
   one without the other, and a retried approval delivers nothing twice.

### Approval as a trust gate

Because a trusted approver vets every proposal, moderated driving can **safely accept
input from participants who could not be granted Drive** — unauthenticated _anyone
with the link_ suggesters, low-RBAC channel users, or agents. The approval is the
[trust-elevation gate](Multi-Participant-Sessions.md#trust-and-framing-summary): an
`Untrusted` suggestion becomes a `Trusted`, owner-vouched message the moment a driver
approves it. Un-approved proposals never enter the agent's context at all, so a
lower-trust audience carries no prompt-injection surface until a human elects to
forward it.

### Agent collaborators as suggesters

A suggester need not be human. A **peer or advisor agent**
([Multi-Participant Sessions §Messaging Other Agents and People](Multi-Participant-Sessions.md#messaging-other-agents-and-people))
can be plugged into moderated driving so its `ah agent command message` proposals land in the
same approval queue instead of reaching the target agent directly — a reviewer that
suggests a course-correction, a research assistant that proposes the next prompt, or
a specialist agent advising the driver. This is the **same shape** as the Manager
proposing an answer to a parked implementer question and a human approving it
([Manager-Agent-Invocations §Answer implementer question](Manager-Agent-Invocations.md#answer-implementer-question)):
an automated participant produces a candidate; a human (or a policy) decides.

Consequently the **approver, too, may be automated**. The proposal queue is governed
by the same [answering policy](Agent-Question-Automation.md#answering-policy-the---auto-answer-knob)
and [autonomy curve](Manager-Agent.md) that decide whether Agent Harbor auto-answers
an agent's question or defers to a human: per the grant's `approval_policy`, a
proposal from a given suggester class can be **auto-approved** within a consent
boundary, **auto-approved after a delay** if no human intervenes, or **always held**
for human approval. Human moderation and automated manager answering are thus two
settings of one dial — a shared proposal/approval surface with a configurable
approver — not two mechanisms. When the policy defers, the [human-fallback inline
card + inbox](Agent-Question-Automation.md#human-fallback-inline-card--inbox-on-stop)
is the approver's surface.

**Who approves is org-derived.** Rather than pinning approval to a single named
person, a moderated grant routes proposals to whoever holds the relevant
request-category grant in [org context](Organizational-Context.md) (`task.steer` for
steering proposals, `product.decision` for a product call, `publication.approve` for
an outward-facing action), and follows the org's **escalation chain** — "first
reachable wins" — when the primary approver is away. Auto-approval keys off the same
authority: a proposal from a role that itself holds the grant can auto-approve, while
one from an under-granted or unbound suggester is always held. This makes a
product-owner's suggestion carry decision weight and a contributor's the same content
carry none, mirroring the org spec's "a thumbs-up from the product owner is decision
authority; from a contributor it is sentiment" — realized here as the approval
routing, not as anything the suggester can assert about themselves.

### Roster, presence, and authority

A Suggest grantee joins the roster as a `Collaborator` with a **suggest-only**
capability; a join announcement is emitted only when their first proposal is
approved (an un-acted proposal does not change the agent's context, so there is
nothing to announce earlier). The presence strip distinguishes viewers, suggesters,
and drivers, and shows the pending-proposal count to approvers. Owner authority
extends over the queue: the owner can designate which Drive-holders may approve,
promote a suggester to Drive, downgrade a driver to suggest, or clear the queue; and,
as everywhere, a grant never exceeds the owner's own access and ends with it.

**Presence is not the roster.** The roster holds the participants that can
deliver messages, folded from recorded participant events; the Owner is always
in it, whether or not a participant event was ever recorded for them
([Multi-Participant-Sessions.md § Roster lifecycle](Multi-Participant-Sessions.md#roster-lifecycle)).
Who is _watching_ is live **presence**: one attachment per connected terminal
— the terminal the session was launched from, `ah session attach`, a WebUI
terminal panel, a server relaying any of these — with its role (`viewer` when
read-only, `driver` when read-write). An attachment is listed while it is
connected and is never recorded as a participant event, so attaching or
detaching emits no join or departure announcement into the agent's context;
those are for participants who can deliver messages. `GET
/api/v1/sessions/{id}/participants` returns both: the roster as `participants`
and presence as `attachments`. For a session running on a machine connected to
a server through its reverse stream (a direct session,
[Auto-Daemonization.md § Daemon as local proxy](Auto-Daemonization.md), item 6),
that machine serves every attachment, relayed ones included, so the server asks
it for the whole answer.

## Access Control

The per-session **capability grant** is the first mechanism by which someone who is
**not a member** of the owning workspace can reach a single session — at exactly the
granted scope. It composes with, and never bypasses, the identity and authorization
controls already in force. The **baseline rules are enforced by the open-source
server**; the hosted platform and enterprise deployments layer additional policy on
top.

### Baseline (enforced by the OSS server)

- **Minting** a share requires the owner to hold at least `operator` on the
  session's workspace (a `viewer` cannot re-share). Deployment policy can restrict
  minting further (e.g. only `owner`/`operator`, never a plain member).
- **Effective authority is the intersection with org context.** The share grant
  decides who may _reach_ a session; the [Organizational
  Context](Organizational-Context.md) `.ah/org/` policy decides what a reached person
  may _do_ to it. A grantee's effective capability is the **intersection** of the
  link's mode and the request-category grants their org role holds for the project —
  the same intersection rule the org spec applies to inbound instructions.
  Concretely, **Drive requires the grantee's role to hold `task.steer`** for the
  session's project; a grantee who lacks it is capped at **Suggest** even on a drive
  link (their input is recorded as a suggestion and routed to an approver — exactly
  the behavior [Organizational-Context §Manager Agent](Organizational-Context.md#manager-agent)
  already specifies for an under-granted instruction). An identity that does not
  resolve to a bound person is **untrusted** and may, at most, suggest.
- **Observation is a weaker grant than Drive.** Seeing a session in the fleet
  monitoring stream, in `list` or in `show` requires `session.observe`
  ([Organizational-Context.md](Organizational-Context.md)) for every project and every
  sensitive data source the session touches, on top of team membership at `viewer` or above
  ([Fleet-Monitoring.md](Fleet-Monitoring.md) § Session visibility). `task.steer` still
  gates Drive and does not imply `session.observe`. A session that touches no resource
  is visible to every team member unless it is marked incognito. A hub with no
  `session.observe` grant configured admits every team member as an observer.
- **Drive is always authenticated.** A drive grant requires the grantee to sign in
  (so every steering message is attributable to a real identity in the record).
  _Anyone with the link_ applies to **view** (and, under policy, **suggest**) only.
- **Redaction for external scopes.** When scope is broader than `org_members`,
  secret/credential scrubbing is forced on and the owner is shown what will be visible
  before the link is minted. This scrub is **secret-scrubbed best-effort, not
  sanitized**: it is a regex pass over known secret/credential shapes (API keys,
  tokens, cloud keys, PEM headers, URL-embedded creds), so novel token formats can
  slip through and benign strings that look secret-shaped may be over-redacted
  (false positives are accepted for a shared view). It is not a guarantee that a
  stream is free of sensitive data — only that the known shapes are removed.
  Operators who want to redact beyond secrets can opt into content-category
  redaction with `sharing.redact-categories` (default **off**), which additionally
  replaces the values of file-path, tool-output, and/or file-content fields in an
  external viewer's stream with category placeholders (`[FILE_PATH_REDACTED]`,
  `[TOOL_OUTPUT_REDACTED]`, `[FILE_CONTENT_REDACTED]`). Secrets are always scrubbed
  regardless of this setting. Owner / `org_members` views are never redacted.
  External redaction applies to every surface a grantee reaches: the **live SSE
  stream**, the **recording seek/moments grid**, and the diff, file, file-content,
  snapshot and conversation-export responses, all through one authorize-and-redact
  step, and **raw recording bytes stay owner-only** (an external
  seek is grid-only — the base64 PTY byte stream is never scrubbed and never
  served externally, because byte-level secret scrubbing is not reliable).
- **Authority is checked per request, and a changed grant reaches open
  connections.** The descriptor a join resolved is not a standing
  credential: every steering message, suggestion, approval, export and
  stream subscription resolves the grant again, as permalink resolution
  does, and is refused when the grant no longer allows it. When a grant is
  revoked, downgraded or expires, a participant is removed, or the session
  ends (a completed session offers View only), the server closes that
  grantee's open event streams and command channels at once with a reason
  (`share_revoked`, `share_expired`, `participant_removed`,
  `share_downgraded`, `session_ended`). A downgraded or ended grantee may
  reconnect, and is then served at the new mode; a removed participant may
  not ([Owner authority](#owner-authority)); a draft in a composer the
  new mode no longer allows stays in the viewer's browser and is not sent.
- **Audit.** Minting, opening, viewing, suggesting, driving, approving, downgrading,
  and revoking are recorded (who, which grant, when, from where) in the session /
  server audit log and surfaced in the Manage panel. Every co-driver steering message
  is already in the session record via its participant attribution. Removing a
  participant is recorded like a downgrade. The approver of a proposal that a
  policy approved is the policy, in the record and in the message the agent
  gets, never the person who proposed it. _Approved 2026-12-27 by the principles
  council (q-20261226T032906-8ada54)._

### Hosted-platform and enterprise additions

- **Scope ceiling by tenant policy.** A tenant's `share_policy` sets the **maximum
  scope** any member may mint. The default hosted policy allows up to _Signed-in
  users_; **enabling _Anyone with the link_ is an explicit tenant opt-in**, and
  enterprise tenants may forbid it entirely or require it to carry a mandatory TTL.
  This keeps the strong tenant-isolation posture
  ([Enterprise-Control-Plane](../platform/specs/Enterprise-Control-Plane.md))
  intact: cross-org reach is only ever a deliberate, scoped, auditable grant, never an
  ambient capability. (A single-server OSS deployment has one trust domain, so this
  ceiling is an operator config rather than a multi-tenant boundary.)
- **Enforced SSO / domain policy.** For `signed_in`/`org_members` scopes the
  platform's [front-door identity](../platform/specs/Platform-Hosted-Front-Door-and-Identity.md)
  and any enforced-SSO gate apply to the grantee's login as usual.
- **Managed identity + metering.** The platform resolves grantee identity through its
  hosted directory and meters concurrent external viewers/drivers for billing; see
  [Entitlement](#entitlement).

### Entitlement

On a self-hosted OSS server there is **no per-seat metering** of viewers or drivers;
what a deployment allows is the operator's config. On the hosted platform, read-only
sharing within the org is available on all paid tiers, while **external** (_Anyone
with the link_) sharing and **collaborative / moderated driving** are gated by the
commercial tier and per-tenant policy (see
[Platform-Commercial](../platform/specs/Platform-Commercial.md) §Pricing Tiers);
concurrent external viewers/drivers may be metered.

## Deployment: OSS Server and the Hosted Platform

Session Sharing follows Agent Harbor's [open-core
boundary](../platform/specs/Platform-Commercial.md#server-open-core-boundary-durable-execution--ha)
and the WebUI [Feature-Slots
pattern](../platform/specs/Platform-Commercial.md#architectural-separation--feature-slots-pattern):
the **mechanism ships in the AGPL server**; the **commercial package adds the
managed, at-scale, multi-tenant layer**.

| Concern                                                                                     | Open-source server (AGPL)     | Hosted platform / enterprise adds           |
| ------------------------------------------------------------------------------------------- | ----------------------------- | ------------------------------------------- |
| Share modes, permalink resolution, capability tokens                                        | ✅ full                       | —                                           |
| Viewer, co-driving, moderated-driving runtimes                                              | ✅ full                       | —                                           |
| Share control + Manage panel in the WebUI top bar                                           | ✅ (ships in the core app)    | Metering/entitlement chrome via thin shell  |
| Access-control baseline (mint role, org-context intersection, drive-auth, redaction, audit) | ✅ enforced by the server     | —                                           |
| Serving links under a **custom domain**                                                     | ✅ via config (below)         | Managed `app.agent-harbor.com` domain + TLS |
| Cross-**org** / internet-scale non-member reach                                             | Single trust domain only      | ✅ multi-tenant capability grants           |
| Tenant-wide `share_policy`, enforced SSO on grantee login                                   | operator config on one server | ✅ per-tenant policy + hosted identity      |
| Billing / metering of external viewers & drivers                                            | —                             | ✅                                          |

The WebUI Share control is part of the open-source app; the commercial-only
affordances (viewer metering readouts, the tenant `share_policy` editor) are
thin-shell/upgrade-gated exactly like the other platform feature slots, so the
open-source build renders the working Share control and degrades only the
platform-specific chrome.

### Custom Domains and Permalink Base URL

Because a self-hosted server mints and serves its own permalinks, it must know the
**external origin** those links should use. This extends the existing
`service-base-url` mechanism from [Handling AH URL
Scheme](Handling-AH-URL-Scheme.md#configuration-and-defaults) rather than adding a
parallel one. Layered AH config
([Configuration.md](Configuration.md)) keys:

- **`service-base-url`** — the server's canonical external origin (e.g.
  `https://ah.example.com`). Permalinks are minted against it. In local mode it
  defaults to `http://127.0.0.1:<port>`, and shared links are then only reachable on
  that machine (the Share menu warns when minting an externally-scoped link against a
  loopback origin).
- **`sharing.share-base-url`** — optional override for a **dedicated share origin**
  distinct from the app origin, so an org can serve shares from, e.g.,
  `https://share.example.com` while the app lives at `https://ah.example.com`.
  Defaults to `service-base-url`. Must be an `https://` origin outside local mode;
  the server refuses to mint a non-loopback share link over plaintext `http`.
- **`sharing.default-scope` / `sharing.max-scope`** — the operator's default and
  ceiling for a link's audience scope on this server (mirrors the hosted
  `share_policy`); defaults keep _Anyone with the link_ an explicit opt-in.

Operational requirements for a custom domain: a DNS record for the chosen host, a
TLS certificate the server terminates or a reverse proxy fronts, and — if
`share-base-url` differs from the app origin — a route from that host to the same
server. The server validates at boot that `service-base-url` /
`sharing.share-base-url` are well-formed absolute origins and that any scope
allowing external access has a non-loopback, TLS origin to mint against; it fails
closed otherwise, so a misconfigured deployment never hands out links that resolve to
`localhost`.

## Relationship to Branch/Snapshot Sharing

An existing capability — "Share this task", surfaced as a task-card Share action
and `POST /api/v1/agentharborfs/share` — shares a session's **AgentHarborFS branch or
filesystem snapshot** so another machine (or teammate) can materialize the _code
state_ ([AgentHarborFS Cross-Machine Branch
Sharing](AgentHarborFS/Cross-Machine-Branch-Sharing.md), Editor-Support M45). That is
**orthogonal** to Session Sharing: one shares _files_, the other shares the _live
run and its conversation_.

The two are unified only at the surface: the top-bar **Share** menu offers both —
"Share the session" (this spec) and "Share the code / branch" (AgentHarborFS) — as
distinct entries with distinct links, so a user is never confused about which they
handed out. They can be combined (a viewer who should also fetch the branch gets
both links), but each is minted, scoped, and revoked independently.

## REST Surface

Network-agnostic, added under the session resource:

| Method | Path                                                  | Description                                                                                                             |
| ------ | ----------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| POST   | `/api/v1/sessions/{id}/shares`                        | Mint a share grant `{mode, scope, expires_in?, max_drivers?, approval_policy?}`; returns the permalink + token          |
| GET    | `/api/v1/sessions/{id}/shares`                        | List active grants (owner/operator only)                                                                                |
| DELETE | `/api/v1/sessions/{id}/shares/{grant_id}`             | Revoke a grant                                                                                                          |
| GET    | `/api/v1/sessions/{id}/participants`                  | Live roster (viewers + suggesters + drivers + agents) and live terminal attachments (§ Roster, presence, and authority) |
| DELETE | `/api/v1/sessions/{id}/participants/{participant_id}` | Remove / downgrade a participant                                                                                        |
| POST   | `/api/v1/sessions/{id}/suggestions`                   | Submit a proposal (a Suggest grantee or an advisor agent)                                                               |
| GET    | `/api/v1/sessions/{id}/suggestions`                   | List pending proposals (approvers)                                                                                      |
| POST   | `/api/v1/sessions/{id}/suggestions/{sid}/approve`     | Approve, or edit-and-approve (`{edited_body?}`) → deliver attributed                                                    |
| POST   | `/api/v1/sessions/{id}/suggestions/{sid}/dismiss`     | Dismiss a proposal (`{reason?}`)                                                                                        |
| GET    | `/api/v1/shared/{session_id}`                         | Resolve a permalink; `st` token authorizes; returns the scoped view descriptor (view/suggest/drive, live/completed)     |

The scoped view descriptor is `{sessionId, mode, scope, live, redacted,
description?}`. `description` is the first non-empty line of the session's
task prompt, at most 120 characters, so a joiner can name the session it is
about to steer ([Intents.md § Joining a shared session to drive it](Intents.md#joining-a-shared-session-to-drive-it));
it is absent for a redacted (external) grant. The descriptor does not name the
share's owner: the token resolver returns only the live grant, not who
minted it.

The suggestion endpoints reuse the draft-approval delivery path
([Delegated-Agent-Layer](Delegated-Agent-Layer.md#outbound-policy-and-draft-approval-workflow))
and publish through [Notification Routing](Notification-Routing.md); approval routing
and any auto-approval consult [org-context](Organizational-Context.md) authority.

The existing `GET /api/v1/sessions/{id}/events`, `/conversation`, `/diff`,
`/files`, `/snapshots` endpoints are reused for the viewer, with a scope/redaction
filter applied when the caller is a share grantee rather than a member.

## Testing

Sharing is validated with scenario-based E2E tests per [Designing Automated
Tests](../docs/contributors/Designing-Automated-Tests.md), extending the [Scenario
Format](Scenario-Format.md#multi-participant-session-events) with `shareCreate` /
`shareRevoke`, `viewerAttach` / `viewerDetach`, `participantJoin` /
`participantControl`, and the moderated-driving `suggestPropose` / `suggestResolve`
(propose-edit-submit) events. Only the LLM is mocked; the real grant model, viewer
stream, approval queue, and audit run under test, and `assert.roster` /
`assert.delivered` / `assert.redacted` / `assert.audit` check the observable outcomes.

## Relationship to Other Specs

- [`Multi-Participant-Sessions.md`](Multi-Participant-Sessions.md) — the attributed
  participant model co-driving is built on.
- [`Scenario-Format.md`](Scenario-Format.md) — the sharing/moderation test events that
  validate this spec.
- [`Organizational-Context.md`](Organizational-Context.md) — the role/grant authority
  moderated driving intersects with: `task.steer` gates Drive, and the escalation
  chains route (and can auto-resolve) suggestion approvals.
- [`Agent-Question-Automation.md`](Agent-Question-Automation.md) — the answering
  policy / auto-answer knob and human-fallback surface the suggestion queue reuses.
- [`Delegated-Agent-Layer.md`](Delegated-Agent-Layer.md) — the draft-approval
  workflow the suggest-and-approve pipeline is the same primitive as.
- [`Session-Lifecycle.md`](Session-Lifecycle.md) — `Session::deliver`, live/dormant
  state, and the event stream the viewer projects.
- [`WebUI-PRD.md`](WebUI-PRD.md) — the Task Details header the Share control joins
  and the timeline components the viewer reuses.
- [`Handling-AH-URL-Scheme.md`](Handling-AH-URL-Scheme.md) — the declarative
  permalink/deep-link conventions.
- [`Platform-Commercial.md`](../platform/specs/Platform-Commercial.md) — RBAC,
  tiers, entitlement, and the portal this ships in.
- [`Platform-Hosted-Front-Door-and-Identity.md`](../platform/specs/Platform-Hosted-Front-Door-and-Identity.md),
  [`Enterprise-Control-Plane.md`](../platform/specs/Enterprise-Control-Plane.md)
  — identity, enforced SSO, and tenant-isolation the capability grant composes with.
- [`Third-Party-Web-Integration.md`](../platform/specs/Third-Party-Web-Integration.md)
  — the external-origin viewer patterns reused for anonymous read-only views.
- [`AgentHarborFS/Cross-Machine-Branch-Sharing.md`](AgentHarborFS/Cross-Machine-Branch-Sharing.md)
  — the distinct branch/snapshot share the top-bar menu also surfaces.

## Implementation

- [`crates/ah-recorder`](../crates/ah-recorder): PTY event recording, follower fan-out, and permalink generation
- [`crates/ah-rest-server`](../crates/ah-rest-server): Session sharing REST endpoints, access tokens, and interactive attendee roster
- [`crates/ah-tui`](../crates/ah-tui): TUI spectator view, follower attachment, and collaboration UI

## Key Integration Tests

- [`crates/ah-rest-server/tests/session_join_client_stage1.rs`](../crates/ah-rest-server/tests/session_join_client_stage1.rs): Session join handshake, authentication, and stream attachment
- [`crates/ah-rest-server/tests/session_sharing_cli_tui_m12.rs`](../crates/ah-rest-server/tests/session_sharing_cli_tui_m12.rs): CLI and TUI integration for session sharing links and roster management
- [`crates/ah-rest-server/tests/session_sharing_recording_delegation_m15.rs`](../crates/ah-rest-server/tests/session_sharing_recording_delegation_m15.rs): Recording delegation across shared follower streams
- [`crates/ah-recorder/tests/serve_follower_duplex.rs`](../crates/ah-recorder/tests/serve_follower_duplex.rs): Duplex follower communication and keystroke replication verification
