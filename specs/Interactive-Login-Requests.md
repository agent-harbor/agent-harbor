---
title: Interactive Login Requests
status: Draft
last_updated: 2026-11-16
---

# Interactive Login Requests

## Summary

When any Agent Harbor process needs an authenticated provider session
(ChatGPT, Gemini, Claude, …) to do its work and finds that session **missing or
expired**, it does not fail, spin up an ad-hoc login window on a private clock,
or return an error the caller must interpret. Instead it raises a **durable
`LoginRequest`** — a first-class, top-level resource that appears in the user's
**Inbox** through the _same_ mechanism as agent feedback-requests,
`request_user_input`, and blocking agent-questions. The requester **pauses
durably** and **resumes** the instant the request completes. The user opens the
Inbox, interacts with the login task, and completes the OAuth login in a **live
browser surface owned by the request** — a surface that never outlives the
request and is there whenever the user opens it while the request is open. When the existing `verifyLogin` detector observes
an authenticated session, the request resolves to `Completed` and the paused
process is unblocked.

A `LoginRequest` is therefore **not a parallel subsystem**. It is a new _kind_
of durable request layered on the exact substrate that already carries agent
feedback: the [`Session`](Session-Lifecycle.md) park/resume seam
(`Session::deliver`), a REST request record that mirrors `FeedbackStatus`, and
the WebUI Inbox's blocked-bucket card. What is _new_ is that the Inbox card
embeds a **live, interactive login surface** (rather than a static
`content_dir` iframe), and that the surface's lifetime is tied to the request's
lifetime rather than to an arbitrary timeout.

This design is the normative replacement for the current ad-hoc interactive
login flow described in
[Agent-Browser-Profiles.md → Login Acquisition Workflow](Agent-Browsers/Agent-Browser-Profiles.md#login-acquisition-workflow)
and [Browser-Automation/Session-Acquisition](../milestones/Browser-Automation/Session-Acquisition.milestones.org).
The zero-friction fast path (status check → browser survey → session import →
final status check) is unchanged and remains authoritative; only the
**interactive fallback tail** — surfacing a login window and waiting for the
user — is redefined here as a durable Inbox task.

## Goals

- Turn "a provider session is missing/expired" into a **durable, user-visible,
  resumable Inbox task**, reusing the feedback/agent-question request machinery
  end to end.
- Guarantee the login **browser surface is bound to the request** — available
  whenever the request is open and viewed, gone once it is terminal; no
  `AH_LOGIN_TIMEOUT_SECS`, no child-exit race, no window that expires while the
  login is still needed.
- Make the surface reachable by **whoever opens the Inbox item** (viewer-centric),
  not only by the process that raised it — the requirement that makes hosted and
  headless deployments work.
- Replace the **single global** remote-view state file
  (`ah-remote-view-state.json`) with a **per-request, request-id-keyed
  registry**, so concurrent logins never collide.
- Let a **task-less** caller (a bare `ah ask`) raise and block on a login the
  same way a task-backed session parks — one model, two entry points.

## Non-Goals

- Replacing the session-acquisition fast path (status check, browser survey,
  best-effort session import). Those stay exactly as specified in
  [Session-Acquisition](../milestones/Browser-Automation/Session-Acquisition.milestones.org)
  and [Agent-Browser-Profiles](Agent-Browsers/Agent-Browser-Profiles.md);
  a `LoginRequest` is raised only when they do not restore a session.
- Redefining the surface **transports**. The nested-Sway `DisplaySession`, the
  `wayvnc → noVNC` remote-view pipeline, and the same-origin `/novnc/` WebUI
  proxy are all kept. Only their **ownership and lifetime** move to the request.
  (The login **engine** is pinned to a real, system Chromium for every provider —
  see §Surface Provider Model — not left as a per-provider Electron/real choice.)
- Introducing a new notification/inbox delivery layer. `LoginRequest` events
  route through the existing [Notification-Routing](Notification-Routing.md)
  `webui_inbox` sink and its inbox state machine.

## Existing-Systems Study (what this reuses)

This model is deliberately DRY: every layer already exists for feedback and
agent-questions. A `LoginRequest` reuses each one and adds only the login-specific
surface.

### Park / resume substrate — `Session::deliver`

The [`Session`](Session-Lifecycle.md) abstraction couples a durable
`SessionIdentity` with an optional live process and an authoritative liveness
state, and exposes a **single delivery seam**, `Session::deliver`
(`crates/ah-running-agent/src/session.rs`), that any producer uses to send a
message into a session, liveness-agnostic to the caller. Parking is already
first-class: `Session::await_input` parks a session on a feedback request
(emitting `SessionEvent::SessionAwaitingInput`), and `Session::await_question`
parks on a synchronous blocking agent-question (emitting **both**
`SessionAwaitingInput` and the first-class `SessionEvent::AgentQuestion`). In
every case release is the _same_ path — a `deliver` clears `awaiting_input` and
emits `SessionResumed{deliverer}`; there is no parallel release primitive. The
server-side entry is
`crates/ah-rest-server/src/session_delivery.rs::deliver_to_session`.

`LoginRequest` adds one more park variant on this exact seam:
**`SessionEvent::LoginRequired`**, mirroring `SessionEvent::AgentQuestion`,
carrying the request id, the target provider, and a surface handle. A
task-backed requester parks with a `Session::await_login(request_id, provider,
surface)` transition that — exactly like `await_question` — marks the session
`Dormant`/`awaiting_input`, persists `Paused`, and emits `SessionAwaitingInput`
(the generic park signal) plus `LoginRequired` (the first-class login event).
Completion is released by the ordinary `deliver` path; no new release seam is
introduced.

### Request record + REST resource — mirror of `FeedbackStatus`

The feedback request record and REST resource are the template for the
`LoginRequest` resource:

- `FeedbackStatus` (`crates/ah-rest-api-contract/src/types.rs`) has states
  `Pending → Answered | Expired | Withdrawn`. `LoginRequest` mirrors it with
  `Pending → Completed | Expired | Withdrawn`.
- `CreateFeedbackRequest` (same file) is the template for `CreateLoginRequest`.
- `respond_to_feedback` →
  `deliver_feedback_response_to_session`
  (`crates/ah-rest-server/src/handlers/feedback.rs`) is the template for the
  completion → resume wiring: a completion transitions the record and delivers a
  synthetic "authenticated" message through `deliver_to_session`, unblocking the
  parked `Session`.

### Inbox surface — the blocked-bucket card

The WebUI already renders parked work as **Input-Required inbox** entries: the
"AGENT QUESTION" blocked-bucket card and the Input-Required Modal
([WebUI-PRD](WebUI-PRD.md) §Input Required Modal / §Blocking Question Activity
Card), backed by the inbox (`InboxContext`, the status bar's
`InboxNavigation`; the older `FeedbackInbox.tsx` was removed), routed through
[Notification-Routing](Notification-Routing.md)'s `webui_inbox` sink and its
inbox state machine. The static feedback `content_dir` iframe is the direct
precedent for embedding provider-supplied UI inside a card. A `LoginRequest`
is a **new blocked-bucket card kind** whose body embeds a **live** interactive
login surface instead of a static iframe.

## The Login-as-Inbox-Task Model

```
 requester (ah ask / cloud step / scheduled job)
        │  needs authenticated <provider> session
        │  fast path (status → survey → import → recheck) fails
        ▼
   raise LoginRequest {provider, [task_id], [session_id]}  ──►  REST resource (Pending)
        │                                                          │
        │  block durably                                           │ webui_inbox sink
        │  (long-poll, or Session parks via LoginRequired)         ▼
        │                                              WebUI Inbox: blocked-bucket
        │                                              "LOGIN REQUIRED" card
        │                                                          │ user opens item
        │                                                          ▼
        │                                        request-owned live login surface
        │                                        (LocalDesktop window | RemoteView noVNC)
        │                                                          │ user completes OAuth
        │                                     verifyLogin detects authenticated
        ▼                                                          ▼
   resume  ◄────────────── deliver "authenticated" ◄──── LoginRequest → Completed
```

### Lifecycle and data model

A `LoginRequest` is a **top-level durable resource**, optionally linked to a
task and/or a session. Its status enum mirrors `FeedbackStatus`:

| State       | Meaning                                                                                                                                                                                   |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Pending`   | Login is needed and not yet completed. **The browser surface is available** (spawned on view, see decision 3). The requester is blocked.                                                  |
| `Completed` | `verifyLogin` observed an authenticated session (or the user confirmed completion). The surface is torn down and the requester resumes. This is the analog of `FeedbackStatus::Answered`. |
| `Expired`   | A generous keep-alive elapsed with the requester still absent, or an explicit outer bound was reached. Surface torn down.                                                                 |
| `Withdrawn` | The requester died, or the user cancelled from the card. Surface torn down; the requester (if alive) observes withdrawal and fails cleanly.                                               |

Fields (mirroring `CreateFeedbackRequest` where possible, adding the
login-specific ones):

| Field                         | Purpose                                                                                                                                                                                                                                    |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `id`                          | Stable request id; the **registry key** for the owned surface.                                                                                                                                                                             |
| `provider`                    | Target chat service (`chatgpt` / `gemini` / `claude` / …).                                                                                                                                                                                 |
| `status`                      | `Pending → Completed \| Expired \| Withdrawn`.                                                                                                                                                                                             |
| `task_id`                     | Optional owning task (absent for a bare `ah ask`).                                                                                                                                                                                         |
| `session_id`                  | Optional parked session to resume through `Session::deliver`.                                                                                                                                                                              |
| `owner`                       | Identity permitted to drive the surface (the WebUI session/user that owns the request).                                                                                                                                                    |
| `surface`                     | The surface descriptor (see §Surface Provider Model): kind (`LocalDesktop` \| `RemoteView`), always a **real system-Chromium** engine, and the viewer-reachable handle (top-level window ref, or the `/novnc/` proxy path scoped to `id`). |
| `profile_path`                | The managed **automation** profile the login must land in. The system-Chromium login writes its own login profile, which is carried into this profile on completion (see §Credential carry).                                               |
| `created_at` / `completed_at` | Audit timestamps, mirroring the feedback record.                                                                                                                                                                                           |
| `expires_at`                  | Optional generous outer bound. Absent = "alive while the requester waits".                                                                                                                                                                 |

**Normative decision 1 — top-level resource.** A `LoginRequest` is addressable
without a task or session so a task-less `ah ask` can raise and wait on one.
When a `task_id`/`session_id` is present, the record is linked and the resume
uses `Session::deliver`; when absent, the requester long-polls the request
status directly.

### Detection raises the request

The fast path is unchanged: `LoginAcquisitionOrchestrator::ensure_authenticated`
(`crates/ah-cli/src/login_acquisition/mod.rs`) still runs `StatusCheck →
BrowserSurvey → SessionImport → FinalStatusCheck`. When those steps do **not**
restore an authenticated session, the orchestrator no longer calls the
interactive `acquire_interactively` tail directly. Instead it **raises a
`LoginRequest`** for the provider and profile and hands control to the durable
wait. Likewise, the synchronous in-line reacquire in
`crates/ah-cli/src/cloud_coding.rs::query_chat_service` (the `block_on`
authentication-error arm) is replaced: on an authentication error it raises a
`LoginRequest` and blocks on it, then retries `query_chat_service_once` once the
request completes — rather than driving `ensure_authenticated`'s interactive
tail synchronously on a throwaway current-thread runtime.

### The requester parks and resumes

**Normative decision 2 — block durably, resume on completion.** The requester
does not async-return a "login needed" signal for the caller to poll and
re-drive. It blocks, and it is unblocked by completion:

- **Task-less `ah ask`:** raises the `LoginRequest` over REST and **long-polls**
  its status until `Completed` (retry the provider query) or
  `Withdrawn`/`Expired` (fail cleanly). This is the direct analog of the current
  `awaitLogin` poll loop, but the wait is on a durable resource, not on a
  private browser window's lifetime.
- **Task-backed caller (cloud step, scheduled job, any `Session`):** parks its
  `Session` via `Session::await_login` → `SessionEvent::LoginRequired`, going
  `Dormant` exactly like a feedback park. Completion delivers a synthetic
  authenticated message through `deliver_to_session`, which resumes the session
  (`SessionResumed{deliverer = system}`) and lets it retry the provider call.
  The Prevented-Halts accounting reuses the existing `SessionResumed` deliverer
  field.

Because the park and resume ride `Session::deliver`, the requester survives
process death: a dormant, login-parked session is resumable by the standard
resumer once the request completes. The delivery survives the daemon's death
too. The transition to `Completed` of a request that names a `session_id`
records, in the same transaction, that its delivery is owed; the mark is
cleared when `deliver` has released the session. At start the daemon delivers
every completed request whose delivery is still owed. A delivery carries the
request id, and a session already resumed for that request ignores a repeat,
so a daemon that stops between the commit and the delivery leaves no session
parked on a completed login and none resumed twice.

## Surface Provider Model

The login surface is the browser viewport the user drives to complete OAuth.
The transports are the ones already in the tree; what this spec changes is
**who owns them and how long they live**.

### Surface kinds and engines (kept)

- **`LoginSurface::LocalDesktop`** — Agent Harbor runs on the user's own
  machine: a **real top-level window** in the user's desktop session (no nested
  compositor, no VNC). Requires a display server and interactive TTY, as today.
- **`LoginSurface::RemoteView`** — Agent Harbor runs remote/headless: the login
  window runs inside AH's hidden nested-Sway `DisplaySession` and is surfaced
  through `wayvnc → noVNC`, reached via the same-origin WebUI `/novnc/` proxy.
- **Engine — always a real, system Chromium.** Every interactive login surface,
  for every provider, runs a **real, non-Electron Chromium** — the same browser
  binary the user's own desktop would use. Electron is **never** the login host.
  This is deliberate and provider-independent: OAuth-gated providers reject the
  Electron user agent outright, and Electron's cookie/credential store diverges
  from the system-Chromium layout, so a login completed in Electron would not be
  usable by the automation without a fragile bridge. The login window is the one
  place the engine is not a per-provider choice. (Electron remains the host for
  the _automation_ that later consumes the session; bridging the two is the
  Credential carry, below.)

**Normative decision 5 — viewer-centric surface.** The surface is reachable by
**whoever opens the Inbox item**, not by whoever raised the request. A headless
cloud step that raises a `LoginRequest` cannot itself show a window; the user
opening the Inbox on their own device gets a `RemoteView` surface (or, if they
are on the AH host, a `LocalDesktop` one). The requester's environment does not
determine the surface — the viewer's does.

### Per-request ownership and lifetime

**Normative decision 3 — the request bounds the browser's lifetime.** The
surface is **owned by the request**: it exists only while the request is
`Pending`, is torn down on every terminal transition, and in between is
spawned when a viewer opens it and reaped when no viewer has watched it for a
grace period, as [Login-Surface-Lifecycle.md](Login-Surface-Lifecycle.md) specifies. There is:

- **no `AH_LOGIN_TIMEOUT_SECS`** governing when the window dies — the login
  window's lifetime is bound to the request, not a clock;
- **no child-exit race** — the request, not a child process's exit, decides
  teardown;
- **no global state file** deciding a single active login.

So no browser window expires while the login is still needed, and none
outlives a terminal transition (`Completed` / `Expired` / `Withdrawn`).

**Normative decision 4 — per-request, request-id-keyed registry.** The single
global `ah-remote-view-state.json` (one session at a time) is replaced by a
registry keyed by `LoginRequest.id`. Each request owns its own surface entry —
its `DisplaySession`/window handle, its `wayvnc`/`noVNC` endpoint, its
`/novnc/` proxy scope. Concurrent login requests (different providers, or the
same provider across tenants) never collide.

**Per-request authorization.** Only the request `owner` — via their
authenticated WebUI session — may drive the login surface. The `owner` is a
person: the user, within the request's organization, on whose behalf the
requesting session runs, fixed when the request is created. Every route that
reads or drives the request checks the same predicate (the caller's
organization and user both equal the request's): listing, metadata, the
surface heartbeat, the `/novnc/` proxy and its WebSocket upgrade, input,
cancel and complete. Another member of the same organization is refused like
another organization, and an open viewer socket closes when the predicate
stops holding. The loopback binding and the same-origin WebUI `/novnc/` proxy
are retained, but scoped to the request: the proxy path embeds/enforces the
request id, and access is checked against the request `owner`. A surface is
never globally reachable.

### Completion detection

**Normative decision 6 — auto-detect completion.** Completion is detected by the
**existing `verifyLogin` detector** — the poll loop in
`electron-app/src/main/automation-rpc.ts` (`handleAwaitLogin`). On the first
`authenticated` observation against the login profile, the request runs the
Credential carry (below) and only then transitions `Pending → Completed`, firing
the resume seam (deliver to the parked session, or satisfy the long-poll). The
user may also `cancel` (→ `Withdrawn`) from the card.

### Credential carry — login profile → automation profile

**Normative decision 7 — the login-to-automation carry is an explicit, verified
step.** The login always runs in a real, system Chromium (§engine, above), while
the automation that consumes the session — the Electron-hosted `ah ask` provider
queries — reads a **different** managed profile with a **different** cookie-store
layout. The confirmed session is therefore not automatically visible to the
automation; it must be **carried** into the automation profile. This carry is a
first-class part of completion, never an assumed no-op:

- **On the first `authenticated` observation,** the request runs the profile
  carry defined in
  [Agent-Browser-Profiles](Agent-Browsers/Agent-Browser-Profiles.md): the
  system-Chromium login profile's authenticated cookies and credentialed origin
  state are **re-encoded** from the Chrome/system store layout into the layout
  the Electron automation profile reads. On Linux this re-encodes the
  `--password-store=basic` Chrome-layout `Cookies` (nested `Default/`) into the
  flat store the Electron host consumes; the primitive is
  `primeLinuxChromiumCookiesIntoSession`.
- **The carry is verified before resume.** After the carry the request re-runs
  `verifyLogin` **against the automation profile** (not the login profile). The
  request transitions to `Completed` and fires the resume seam **only** once the
  automation profile itself reports `authenticated`. A login that renders and
  succeeds in the surface but does not survive the carry keeps the request
  `Pending` with a surfaced carry error, rather than resuming a session the
  automation still sees as logged-out.

This closes the failure mode where a user is visibly signed in inside the login
surface yet the provider query still reports `not_authenticated`: the session is
not considered acquired until the profile the automation actually reads confirms
it.

### Lifetime and expiry

**Normative decision 8 — stay open while the requester waits.** A `LoginRequest`
stays `Pending` (surface available) while the requester is waiting. It transitions
to `Withdrawn` on requester death (the long-poll/heartbeat lapses) or explicit
user cancel, and to `Expired` only after a **generous** keep-alive — never an
arbitrary short timeout. The default is "alive while the requester waits";
`expires_at` sets an optional generous outer bound for abandoned requests.

## WebUI Inbox Integration

A `LoginRequest` is a **new blocked-bucket card kind** in the Input-Required
inbox ([WebUI-PRD](WebUI-PRD.md) §Header Input Required Indicator / §Input
Required Modal), rendered with the **blocked** (agent-stopped) visual treatment
just like the "AGENT QUESTION" card:

- Type label **"LOGIN REQUIRED"**, amber/red pulsing accent, sorted into the
  blocked bucket ahead of async feedback requests.
- The card body **embeds the live login surface** — a real top-level window
  handoff for `LocalDesktop`, or the request-scoped `/novnc/` iframe for
  `RemoteView` — where the static feedback `content_dir` iframe is the
  precedent. The surface is live for as long as the card's request is `Pending`.
- The card shows the target provider and a short "sign in to `<provider>` to
  continue" prompt, plus a **Cancel** action that withdraws the request.
- **Explicit success indication (on the same card).** When the request reaches
  `Completed` — that is, **after** the automation-profile re-verification
  succeeds (§Credential carry) — the card renders an unmistakable success state
  **in place**: the embedded surface is replaced by a "✓ Signed in to
  `<provider>` — login complete" confirmation on the very card the user drove.
  The user sees the task succeed where they were working; the surface never
  simply vanishes into a bare "no active session" empty state (the failure mode
  of the standalone `/remote-view` route). The card then resolves and the modal
  advances to the next input-required item, exactly like answering a feedback
  request.
- **Carry failure stays visible.** If the automation-profile re-verify fails
  (the user appears signed in inside the surface but the automation profile does
  not confirm), the card **stays `Pending`** and surfaces the carry error inline
  (§Credential carry) with a retry affordance — it never silently tears the
  surface down or falsely reports success.

Routing uses the existing `SessionAwaitingInput` → blocked-bucket / `webui_inbox`
path in [Notification-Routing](Notification-Routing.md); the `LoginRequired`
event is the first-class signal the card keys off, correlated to the
`LoginRequest` id.

## Multi-Tenant / Hosted Considerations

- The viewer-centric surface (decision 5) is what makes hosted work: the user's
  browser is the viewport, reached through the request-scoped same-origin
  `/novnc/` proxy; the requester may be a headless executor with no display.
- Per-request authorization (decision 4) scopes each surface to its `owner`, so
  a login surface is reachable neither by another tenant nor by another member
  of the same tenant. The registry key is
  the request id; the proxy enforces the owner check.
- Because the record is a top-level durable resource, it participates in the
  same tenant scoping as feedback requests (tenant-scoped stores), and survives
  executor migration and process death like any parked `Session`.
- **Store contract.** `LoginRequestStore` runs every operation (create, get,
  list, transition, expire) in its own transaction signed for the request's
  org (`Database::begin_tenant_tx`), on both backends. In hosted mode
  `login_requests` is under forced row-level security on `org_id`
  ([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#registry)), so the
  database, not only the store's `WHERE org_id = ?`, keeps one org from
  reading or transitioning another org's requests. The request role holds
  SELECT, INSERT and UPDATE: a transition or expiry is an UPDATE of `status` and
  `completed_at`, and nothing deletes a request. It holds USAGE and SELECT on
  `login_requests_id_seq`, which it needs to create a request.
- **Transitions write first.** A transition is one guarded UPDATE
  (`… AND status = 'pending'`) as the transaction's first statement, followed
  by a read-back in the same transaction. When nothing was written, the read
  reports why, in this order: not found, not pending, invalid target. The
  guard stops two concurrent transitions of one request from both succeeding
  on PostgreSQL. The write-first order is what lets it wait for a concurrent
  SQLite writer instead of failing with `SQLITE_BUSY`
  ([State-Persistence.md](State-Persistence.md#concurrency-and-locking)).
- Timestamps are stored as `TIMESTAMPTZ` on PostgreSQL. On the wire they are
  always UTC ISO-8601 with millisecond precision (`YYYY-MM-DDTHH:MM:SS.mmmZ`),
  the same form the SQLite store writes.

## Guarantees That Fix Current Bugs

This model states the following guarantees explicitly, each replacing a concrete
current failure mode:

1. **Browser lifetime = request lifetime.** No `AH_LOGIN_TIMEOUT_SECS`, no
   child-exit race: the window cannot expire while the login is still needed.
2. **Per-request surface.** The single global `ah-remote-view-state.json` is
   replaced by a request-id-keyed registry; concurrent logins never collide.
3. **No ad-hoc `/remote-view`.** There is no globally reachable remote-view
   session; the surface is created, scoped, authorized, and torn down through
   the request, and the `/novnc/` proxy is scoped to the request id and owner.
4. **Durable, resumable wait.** The requester parks on the same substrate as
   feedback; process death does not lose the login — the request persists and
   the session resumes on completion.
5. **System browser for every login, verified carry into automation.** No login
   is ever hosted in Electron; each runs in a real system Chromium. The session
   is re-encoded into the Electron automation profile and re-verified there
   before resume, so a login that succeeds in the surface can never resume a
   session the automation still sees as logged-out.
   _(Observed 2026-07-15: the pre-spec `ah desktop login-session` flow tore its
   surface down on a login-profile `authenticated` signal — reporting "Login
   result: authenticated" and exiting — while `ah ask --service gemini` against
   the same managed profile still returned `not_authenticated`. The window
   collapsed to "No active remote-view session" mid-login. This is the exact
   false-positive completion this guarantee forbids: completion is gated on the
   automation profile confirming, not on the login surface looking signed-in.)_
6. **Completion is shown on the task.** The card that hosted the login renders an
   explicit "✓ signed in — login complete" confirmation **in place** on
   completion; the surface never collapses into a bare "no active session" empty
   state the way the standalone `/remote-view` route did. Success is visible on
   the same task the user was driving.

## Refactor Targets

The following code implements the model and replaces the ad-hoc flow. The
surface **transports** are kept; their ownership/lifetime moves to the request.

- `crates/ah-cli/src/cloud_coding.rs::query_chat_service` — replace the
  synchronous in-line reacquire (`block_on` authentication-error arm) with
  raise-`LoginRequest` + durable wait + single retry.
- `crates/ah-cli/src/login_acquisition/mod.rs::ensure_authenticated` — keep
  `StatusCheck → BrowserSurvey → SessionImport → FinalStatusCheck`; replace the
  interactive `acquire_interactively` tail with raising a `LoginRequest`.
- `crates/ah-cli/src/use_cmd/desktop/login_session_cmd.rs` — remove
  `login_timeout_from_env` (the `AH_LOGIN_TIMEOUT_SECS` child-exit race); the
  window's lifetime is the request's.
- `crates/ah-cli/src/use_cmd/desktop/remote_view_cmd.rs` — replace the global
  single-session `state_path()` / `ah-remote-view-state.json` with the
  request-id-keyed registry.
- `crates/ah-cli/src/use_cmd/desktop/display_session.rs` — keep the nested-Sway
  `DisplaySession`; own it per request.
- **Kept transports:** `wayvnc_provider`, the nested-Sway `DisplaySession`, and
  the WebUI `/novnc/` proxy — their ownership and lifetime move to the request.
- `electron-app/src/main/automation-rpc.ts::handleAwaitLogin` — the
  `verifyLogin` poll becomes the request's completion detector; on the first
  `authenticated` observation it runs the Credential carry and re-verifies before
  transitioning the record and firing the resume seam.
- `electron-app/src/main/automation-rpc.ts::primeLinuxChromiumCookiesIntoSession`
  — the system-Chromium login profile → Electron automation profile cookie
  re-encode; runs as the credential carry on completion, followed by a
  `verifyLogin` recheck against the automation profile before resume. The
  login-surface engine is pinned to a real system Chromium, so this is always a
  cross-store carry, never an in-place read.

## Approval requests and session capabilities (APR-AREQ1–APR-AREQ5)

Stated by the operator on 2026-11-12. The motivating case: an agent that
acquires compute for an organization searches markets, writes to sellers and
hosting providers, and prepares orders, transfers and payments. What the agent
may do on its own is the operator's decision, made per session: from nothing
(every step waits for a person) up to paying. Steps the session may not take
alone wait on one kind of request the person answers in the inbox. The login
request above and the Fleet Balance purchase request
(`specs/Fleet-Balance/Inference-Remedies.md` § The purchase request) are two
cases of it.

### APR-AREQ1: An irreversible outward step needs a capability or a person's approval `[status:approved]`

Before an agent takes a step whose effect outside Agent Harbor cannot be
undone, Agent Harbor resolves the step's capability under the workspace policy
and the session's grants (APR-AREQ4, APR-AREQ7 to APR-AREQ9). If the policy
denies the step, it is refused. If neither the policy nor a grant lets the
session take it alone, the agent raises an **approval request** and waits for
the decision. Such steps include solving a site's captcha through a solver
service, sending a message to a counterparty, accepting an offer, committing to
a seller, accepting a hosting provider's server-transfer token, signing, and
making a payment. The request shows exactly what will happen: the message and
its recipient, the offer and its terms, the transfer and its price, or the
payee, amount and reference of the payment. It also shows the evidence the
agent gathered (captured pages, the thread so far), the session that raised it,
and when it expires. The person approves, edits and approves (where the step is
text), or rejects with a reason. Every decision is audited, and the agent
resumes with it.

### APR-AREQ2: One request substrate for logins, purchases and approvals `[status:approved]`

An approval request is a kind of the durable inbox request this document
defines for logins: the same lifecycle (`Pending → Completed | Expired |
Withdrawn`), the same resume through `Session::deliver` or by long-poll, and
an inbox card. Each request names the
[Organizational-Context](Organizational-Context.md) category its step needs
(`publication.approve` for a message to a new counterparty, `spend.approve`
for an offer or a payment, `legal.approve` for a contract). Only a person
holding that grant may approve it, and no agent approves a request it or
another agent raised.

### APR-AREQ3: Without the capability, the person performs the step on a prepared surface `[status:approved]`

When the session does not hold the capability for paying, entering identity or
address details, accepting a transfer token in a provider's console, or
signing, the approval request carries a live surface prepared up to that step,
as the purchase request does: Agent Harbor navigates and fills in what it
prepared, does not type into payment, identity or address fields, and does not
record the surface. Completion is the person's confirmation or a confirmation
Agent Harbor can verify.

### APR-AREQ4: The operator grants a session capabilities, within limits, at two layers `[status:approved]`

Agent Harbor defines a list of capabilities that may be granted to a session,
each covering one kind of step of APR-AREQ1 (for example: solve captchas,
message approved counterparties, message new counterparties, accept offers,
accept transfer tokens, make payments). A grant carries its limits: amount
caps per step and per period, counterparties or payees, sites, message
templates, and an expiry. Nothing is granted to a session by default, and the
default policy preset (APR-AREQ8) leaves every step of APR-AREQ1 waiting for a
person. Two layers decide what a session holds: a workspace policy sets the
effect of each capability (APR-AREQ7), the ceiling and the defaults for its
sessions, and each session can be narrowed, or raised up to the ceiling,
when it is launched or later, usually by naming a capability profile the
operator defined (for example a procurement profile). A grant limited to
message templates covers only messages Agent Harbor renders itself from an
approved template and the field values the agent supplies; text the agent
writes, even if it names a template, is not covered. Organization policy can
cap what may be granted, or made unattended, at all
([Organizational-Context](Organizational-Context.md), APR-AREQ9).
Grants are listed where the person can revoke them, and each use is audited.

A step a grant or the policy settles is announced in the inbox and waits a
cancel window before it happens; the person can cancel it there. The window is
configurable per capability. A window of `0` is a valid setting: the step
happens at once and is not announced in the inbox (it is still audited). It is
never the default for a capability that changes or sends something outside
Agent Harbor; it is the default for a capability of class `read` or `local`
(APR-AREQ9). _(For connector capabilities an organization may turn
windows off with `connectors.cancel_windows = "off"`:
[Department-SaaS-Connectors.md → Configuration knobs](Department-SaaS-Connectors.md#configuration-knobs);
approved 2026-12-01 by ZK (drop-in package).)_

✓ _Approved 2026-11-28 by operator (relayed by fm-mgr) (2026-11-16,
Department SaaS Connectors decisions P and O; revised 2026-11-24 to APR-AREQ7
to APR-AREQ9):_ the list of
capabilities also holds the connector capabilities of
[Department-SaaS-Connectors.md → Capabilities and Grant Bundles for Connector Tool Calls](Department-SaaS-Connectors.md#capabilities-and-grant-bundles-for-connector-tool-calls)
(`ledger.read`, `cms.draft.create`, `contracts.send`, …), each with a bundle
(the category a person needs) and a class. A session can be granted a connector
capability of any class, within the organization cap and the workspace ceiling
(APR-AREQ9 item 4). When such a grant covers a held connector call, the call is
settled by the grant: it is announced, waits the cancel window and is audited
as a use of the grant. Granting a capability, and approving a request whose
step needs one, requires a person who holds the capability
([Organizational-Context.md → Capabilities and grant bundles](Organizational-Context.md#capabilities-and-grant-bundles)),
directly, through a grant bundle or through its category, rather than only
the category. A grant of a top-level or connector capability (a capability
set, revised 2026-11-27 to the operator's answer of that day, relayed by
fm-mgr, and on 2026-11-28 to cover writes as well) covers the members the set
had when it was granted, which the grant records
([Capability sets](Department-SaaS-Connectors.md#capability-sets-families-connectors-and-tools)).

### APR-AREQ5: Payments use a vault payment method the agent never sees `[status:approved]`

A session granted the payment capability pays with a payment method stored in
the Agent Harbor vault (preferably a virtual card with its own limits, or a
bank-transfer template). When the agent asks to pay, Agent Harbor fills the
payment fields from the vault itself; card numbers, bank account numbers and
identity documents never enter the agent's context, transcripts or recordings.
The grant's caps and payee list apply to every payment, and each payment is
audited.

### APR-AREQ6: Only the person can decide a request or drive its surface, even on the agent's own host `[status:approved]`

Decided by the operator on 2026-11-14, after the AQ4 review found that a process
running as the same user on the daemon's host can reach an approval surface
through the request-scoped noVNC proxy or the surface browser's DevTools port,
and can call the decision route of a local server whose REST authentication is
off. Deciding an approval request, opening its surface, and connecting to that
surface's remote view require a person credential that the agent's sandbox
cannot read, confirmed by the operating system (Touch ID, Windows Hello or the
user's password) and bound to the request. The surface browser is owned by the
server that guards it and is driven over a pipe, never over a debugging port
another local process could open. On a hosted deployment, where no OS of
the person's is at hand, the confirmation is a WebAuthn passkey assertion with
user verification (Touch ID, Face ID, Windows Hello or the authenticator's PIN),
bound to the request (operator, 2026-11-17). Until a deployment meets this
requirement, the payment capability (APR-AREQ5) cannot be granted there.

_Superseded in part 2026-12-13 by APR-AREQ17 (operator decision):_ on a local
server, a decision an approved local front-end app (APR-AREQ16) sends with its
app credential takes effect without an operating-system confirmation per
decision. The rest stands: opening a request's surface and its remote view,
and deciding from any caller that is not an approved app, still need the
person credential confirmed by the operating system.

**Replacing a lost passkey** (☐ planned, hosted deployments). This is not part
of APR-AREQ6 and doesn't change it. A person with
several passkeys removes a lost one by confirming with another. A person who has
lost the last one has two ways back, and both end with that person registering a new
first passkey from their signed-in browser session:

- a **recovery code**. A set of single-use codes, each of at least 80 random bits, is
  shown once, when the first passkey is registered. The server stores only their hashes,
  compares them in constant time, and allows five failed attempts an hour per person,
  then stops and notifies the person. A code permits one registration. It never decides
  a request or stands in for an assertion;
- a **reset by an administrator** of the organization. The administrator confirms
  with their own passkey, can't reset their own, and can't register one for the
  person. An agent, an API token and the person's own session can't reset. The
  person then registers within 24 hours, from a session signed in after the reset.

Either way the person's old passkeys, unused recovery codes and open confirmations stop
working, and a new set of codes is shown with the new passkey. Each removal, use of a
code, lockout and reset is audited. The person is notified at once by email and in each
signed-in session, and no reset is made without that notice.
_Design choice, 2026-12-27._

### APR-AREQ7: Every capability has an effect, set by the workspace admin `[status:approved]`

Decided by the operator on 2026-11-24, after the operator's directive of
2026-11-23: "We need to model everything as granular privileges/capabilities
and the user operator (the workspace admin) can configure the system in any
possible way, from everything requiring approval, to everything running fully
unattended. This applies to any SaaS connector, not just QuickBooks." APR-AREQ7
to APR-AREQ11 add a **policy layer** to the grants of APR-AREQ4; APR-AREQ1 and
APR-AREQ4 were amended with them the same day.

**Capabilities.** Every step an agent or a trigger can ask Agent Harbor to take
outside it, whether it runs alone or waits for a person, has exactly one
capability from one closed registry that Agent Harbor owns. The registry holds
the step capabilities of APR-AREQ4 and the connector capabilities of
[Department-SaaS-Connectors.md → Capabilities and Grant Bundles for Connector Tool Calls](Department-SaaS-Connectors.md#capabilities-and-grant-bundles-for-connector-tool-calls),
which that document lists or derives from the manifests of the connectors the
server serves, with their tools and trigger operations. _(Amended 2026-11-28
by the capability model, approved by operator (relayed by fm-mgr).)_ Each entry
has a name, a **family** (the first segment of a dotted name; the step
capabilities form the family `step`), a **class**, a built-in bundle (one of
`publication.approve`, `spend.approve` and `legal.approve`, as in
[Organizational-Context.md → Capabilities and grant bundles](Organizational-Context.md#capabilities-and-grant-bundles)),
an optional capability it refines, a default cancel window, and the limit
fields that can apply to it (APR-AREQ9).

The classes, from least to most consequential:

| Class     | The step                                                                       |
| --------- | ------------------------------------------------------------------------------ |
| `read`    | reads an outside system's data into Agent Harbor and changes nothing there     |
| `local`   | is computed inside Agent Harbor from its arguments and sends nothing out       |
| `draft`   | creates something unpublished outside, which commits nothing                   |
| `record`  | changes something outside that only the organization sees                      |
| `outward` | reaches someone outside the organization (a message, a post, a solver service) |
| `spend`   | commits money (an offer, a transfer, a payment)                                |
| `binding` | binds the organization to a third party (a signature)                          |

The step capabilities of APR-AREQ4 have these classes: `solve_captcha`,
`message_approved` and `message_new` are `outward`; `accept_offer`,
`accept_transfer_token` and `pay` are `spend`; `sign` is `binding`.

A message step is `message_approved` when its counterparty is approved, and
`message_new` otherwise. As
[Communication-Channels.md EML-AREQ2](Communication-Channels.md) puts it, the
first message to a counterparty the person has not approved waits on an
approval request; so a counterparty is approved when a person approved it:
(i) a person approved a message to that address (the thread it started is
bound), or (ii) the address is on the `counterparties` limit of a grant or of a
policy entry, which a person set. A message the policy or a grant settled on
its own does not make its address approved; only a person does (manager,
2026-11-24, settled from EML-AREQ2).

**Operations.** The policy resolves an **operation**: the capability of the
step plus the attributes Agent Harbor knows about it. Today the only attribute
is the **tier** of a connector tool, which says where the call runs. One
capability can cover tools in different tiers (one connector's reads run in the
session, another connector's reads of the same kind only through the executor),
so the tier must take part in the resolution. Department-SaaS-Connectors.md
defines the tier values and the tier of each connector operation. A step
capability of APR-AREQ4 has no attributes.

**Effects.** The workspace policy gives each operation one of three effects:

- `unattended`: the step is taken without a person, within the entry's limits
  (APR-AREQ9);
- `approval`: the step waits for a person, as APR-AREQ1 describes, unless a
  session grant covers it (APR-AREQ4);
- `denied`: the step is refused. No request is raised, and no grant or person
  can let it through. Only a change of the policy can.

**Contexts.** An effect is set for two contexts, separately or together:
`session`, a step an agent session asks for (whatever started the session), and
`trigger`, an operation the server performs itself for a trigger with no session
(defined for connectors in Department-SaaS-Connectors.md: a webhook's dispatch
and one poll's read). A session that a trigger starts makes its own steps in the
`session` context. In the `trigger` context no agent chooses the step or its
arguments, so its risk differs. A `trigger` value is accepted on every key and
has no effect on capabilities that have no trigger operation.

**Keys.** An entry of the policy is keyed by one of:

| Key                 | Matches                                                                            |
| ------------------- | ---------------------------------------------------------------------------------- |
| `<capability>`      | every operation of that capability, and of its members when it is a capability set |
| `family:<family>`   | every operation of a capability of that family                                     |
| `class:<class>`     | every operation of a capability of that class                                      |
| `bundle:<category>` | every operation of a capability of that built-in bundle                            |
| `tier:<tier>`       | every operation whose tier is `<tier>` (connector tools only)                      |
| `*`                 | every operation                                                                    |

`family:`, `class:`, `bundle:` and `tier:` are the **shorthand** keys. A new
operation attribute would need a change of this requirement, not only of a
connector manifest. An organization bundle (`[[org.bundles]]`) is not a key,
because one capability can be in several of them.

An entry's value is one effect for both contexts, or the effect for each
context. It may also carry `limits` (the limits of a grant:
`CapabilityLimits`, amounts in minor units of a named currency, as APR-AREQ4
grants have) and a `cancelWindowSeconds`. An entry keyed by a capability set
may also carry `exclude` and `admitted`. _(This sentence, and the capability
sets in the key table's first row, amended 2026-11-28 by the capability
model, approved by operator (relayed by fm-mgr).)_

**Precedence.** For an operation O of capability C in context X, the workspace
effect is the first of:

1. the entry keyed by C, if it sets X, or else the entry of a capability set
   that contains C, found as Department-SaaS-Connectors.md § Capability sets
   says _(amended 2026-11-28 by the capability model, approved by operator
   (relayed by fm-mgr))_;
2. the strictest of the shorthand entries that match O and set X (a `tier:`
   entry ranks with the `family:`, `class:` and `bundle:` entries, not above
   or below them);
3. the `*` entry, if it sets X;
4. the effect the preset (APR-AREQ8) gives O in X, found by rules 1 to 3 over
   the preset's own entries;
5. `approval`.

`denied` is stricter than `approval`, which is stricter than `unattended`. When
two shorthands disagree, the safer one wins, and an admin who means otherwise
writes the entry for the capability, which always wins over every shorthand,
`tier:` included. So two operations of one capability can have two effects only
through shorthands or the preset; an entry for the capability gives all its
operations the same effect. An operation of a capability R that refines P, when
R has no entry of its own, takes the stricter of its own effect by rules 2 to 5
and the effect of the same operation (same tier) under P, so a refinement can
only make a step stricter.

**Reserved decisions.** Some decisions are not capabilities, and no policy makes
them unattended: deciding a request (APR-AREQ6), changing a policy or granting a
capability (APR-AREQ10), and the site-pack trust gates of
[Extensions.md SITE-AREQ2 and SITE-AREQ3](Extensions.md) (running a pack version
that is not signed, promoting it, publishing it).

### APR-AREQ8: Presets span the range, and the default keeps today's behaviour `[status:approved]`

A workspace policy names one **preset** and adds entries to it. Agent Harbor
owns the presets. Each is a fixed set of entries, resolved by the precedence of
APR-AREQ7 below the admin's own entries, and applies to both contexts:

| Preset                | Entries                                                          | In words                                                                                                                                                              |
| --------------------- | ---------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `approve-all`         | `*` = `approval`                                                 | Every step waits for a person: every read, draft, message, payment, poll and webhook dispatch                                                                         |
| `standard`            | `tier:read_only` = `unattended`; `tier:write_gated` = `approval` | What Agent Harbor did before the policy layer                                                                                                                         |
| `unattended-reads`    | `class:read` and `class:local` = `unattended`; `*` = `approval`  | Every read runs alone; every change outside waits                                                                                                                     |
| `unattended-drafts`   | as `unattended-reads`, plus `class:draft` = `unattended`         | Also unpublished drafts                                                                                                                                               |
| `unattended-internal` | as `unattended-drafts`, plus `class:record` = `unattended`       | Also changes only the organization sees                                                                                                                               |
| `unattended-all`      | `*` = `unattended`                                               | Fully unattended: every step runs without a person, including messages, offers, payments and signatures; each change outside is announced and waits its cancel window |

Each preset leaves unattended everything the one before it does. The
organization cap (APR-AREQ9) bounds every preset, and an admin can make any
capability stricter or looser than its preset with an entry.

`standard` reproduces what Agent Harbor does today. Its entries are
`tier:read_only` = `unattended` and `tier:write_gated` = `approval`, and
everything else falls to `approval`: every step capability of APR-AREQ4 waits
for a person unless a session grant covers it, a connector tool in the read
tier runs alone, and a write-gated connector tool (including the reads of a
connector whose reads are write-gated) is held. Which operations are in which
tier (a webhook dispatch counts as `read_only`, a poll takes its tool's tier)
is Department-SaaS-Connectors.md's. That document also keeps the invariant the
presets rely on to nest: every operation in the read tier has a capability of
class `read` or `local`, and every trigger operation one of class `read`. A
new workspace, and every existing one, starts with `standard` and no entries,
so the policy layer changes nothing that runs until an admin changes a
policy.

### APR-AREQ9: How the policy composes with the other layers, and what it records `[status:approved]`

**Order.** For every step, Agent Harbor resolves, in this order:

1. **Refusals no policy changes.** A connector tool that is forbidden or not
   classified is refused (Department-SaaS-Connectors.md), with no lookup.
2. **The organization cap.** The organization policy of APR-AREQ4, and the cap
   that the trusted layers of the workspace's org configuration (tenant, team,
   user) set in `[org.capability_policy.cap]`, give per key the loosest
   effect a workspace may set, and optionally bounds on `limits` and a minimum cancel window. A cap takes the same keys,
   `tier:` included, and resolves by the same precedence, without a preset; an
   operation no cap entry matches is not capped. When both caps match, the stricter applies. This is how an
   organization keeps a hard rule, such as "every signature needs a person"
   (`sign` = `approval`), for all its workspaces.
3. **The workspace effect** (APR-AREQ7), made no looser than the cap.
4. **Session grants** (APR-AREQ4), in the `session` context only. The
   workspace ceiling keeps its meaning, what one session may be granted beyond
   the workspace effect, and the workspace defaults and profiles keep theirs:
   - under `approval`, a grant in force that covers the step settles it, as
     today;
   - under `unattended`, a `deny` spec of the session (APR-AREQ4's narrowing)
     makes the step `approval` for that session, so a session can be launched
     stricter than its workspace;
   - under `denied`, no grant raises the step.
     The organization cap and the workspace ceiling, not a capability's class,
     limit what may be granted; this replaces the class restriction of the
     2026-11-16 paragraph in APR-AREQ4.
5. **Limits.** An `unattended` entry with `limits` covers a step only within
   them: the caps per step and per period, the counterparties or payees, the
   sites and the templates, exactly as a grant's limits cover a step. A period
   cap counts the uses recorded on the entry, across all the workspace's
   sessions. The period bound (`periodCap`) of an organization cap entry is a
   counter too: it counts the uses of every operation the cap entry caps,
   whichever workspace entry decides it, across all the workspace's
   sessions, and a step that would take it over the bound is outside the cap's
   limits _(amended 2026-11-28 by the capability model, approved by operator
   (relayed by fm-mgr))_. A step outside the limits is `approval` and is
   routed to a person.
   A step in another currency than the limits' is outside them; it is not
   converted _(except, for connector capabilities, where the organization
   turns on `connectors.currency_conversion`:
   [Department-SaaS-Connectors.md → Amounts in minor units and other currencies](Department-SaaS-Connectors.md#amounts-in-minor-units-and-other-currencies);
   approved 2026-12-01 by ZK (drop-in package))_. Limits bind only steps the server settles, so a capability of
   class `read` or `local` takes no limit fields. A limit field that no
   operation the entry's key matches can take (per the registry, for example
   `templates` on a payment, or an amount on a capability with no amount) is
   refused with `400` when the policy is written, never ignored. Limits name
   no provider, extension or tool: a capability's limits cover all its
   providers alike. A capability of class `spend` is `unattended` only with a
   per-step cap and a period cap, in a named currency, on the entry that makes
   it so: a policy write after which any `spend` capability would resolve to
   `unattended` in either context through an entry or preset without both caps
   is refused with `400`, naming the capability and the key. So choosing
   `unattended-all` needs an entry with those caps for the `spend` class. An
   `unattended` entry of another class with no limits is uncapped, and the
   WebUI says so before it is saved.
6. **Spend envelopes** (`[org.spend]`) stay a person's: they apply when a person
   approves. A step the policy settles has no person, so the entry's limits
   bound it instead.
7. **Escalation** is unchanged for steps that wait for a person: the chain for
   the capability, then for each capability set that contains it (its
   connector capability, then its top-level capability), then its bundle
   category's, then `default` _(amended 2026-11-28 by the capability model,
   approved by operator (relayed by fm-mgr))_. A denied step is not routed.
8. **The cancel window** (below).

**Requirements the policy does not lift.** An `unattended` payment still pays
only with a vault payment method the agent never sees (APR-AREQ5), and only
where APR-AREQ6 is met. A step the agent cannot take itself is still performed
on a prepared surface (APR-AREQ3), by Agent Harbor when the step is settled. A
message under a template limit is still covered only when Agent Harbor renders
it (APR-AREQ4).

**Cancel windows.** A step the policy settles waits the entry's
`cancelWindowSeconds`, or, when the entry names none, the capability's default,
raised to the cap's minimum. The default is `600` seconds for every class except
`read` and `local`, whose default is `0`. During the window the step is
announced in the inbox to the people who could have decided it (the chain and
the holders of the capability), and any of them, or a policy admin, may cancel
it; a cancelled step is rejected with the note "cancelled in the cancel window"
and its use on the entry is given back. A window of `0` runs the step at once
without an inbox announcement, and still records it.

**The settlement record.** Every request and connector proposal records who
settled it: `decision.kind` is `person`, `grant` or `policy`. A policy
settlement records `subject = "policy:<policy id>@<revision>"`, no person, the
time, and `policy = { scope, workspace, revision, key, context, effect }`, the
entry that decided. A use is recorded on that entry (time, request id, amount),
and on each organization cap entry with a period bound that caps the step,
which a period cap counts and a cancellation gives back. _(Amended 2026-11-28
by the capability model, approved by operator (relayed by fm-mgr).)_ The request's audit
trail, and for a connector proposal its artifact's `## Decision` section, says
"Settled by workspace policy revision N, key K, context X", followed by the
execution receipt. With a non-zero window, the announcement and any
cancellation are recorded too. A step that runs inside the session without a
request (a connector read under `unattended`) is still recorded, naming the
session, the capability, the context, the effect and the policy revision.
Department-SaaS-Connectors.md says where (the gateway's call log, which the
server collects), so a read needs no extra call to the server. No credential or payment detail is
in any of these records.

### APR-AREQ10: Only a person changes the policy, every change is audited, and held steps follow the policy in force `[status:approved]`

**Who.** A workspace policy is changed by a person who holds `org.change` in
that workspace's merged org configuration (in a solo workspace, the local
owner), presenting the person credential of APR-AREQ6. The organization policy
needs `org.change` at the organization's own level. An agent's credential
changes neither, and neither does a file the agent can write: a workspace or
repository configuration file may only make an effect stricter, and a looser
value there is ignored with a warning. A change that makes a capability of
class `spend` or `binding` `unattended`, by any key, also needs the person's
confirmation of APR-AREQ6 (the operating system's prompt locally, a passkey
with user verification on a hosted deployment), as making `pay` a workspace
default does today, and is refused where APR-AREQ6 is not met.

**Audit trail.** Each change appends a `policy_changed` entry to the policy
record's audit trail with: the person, the credential presented, the revision
before and after, the preset and every entry changed with its old and new
values, and the list of capabilities whose effective effect changed in each
context. Each change increases the revision by one.

**Held steps.** A change applies to steps held after it. A request already
waiting for a person is not settled by a later loosening; a person decides it.
After a loosening, the WebUI offers the admin "settle the N pending requests
the new policy would settle". Each is recorded as that admin's own approval
(`decision.kind` `person`), and needs everything approving it one by one needs:
the capability, the spend envelope and the person credential of APR-AREQ6.
A tightening applies to every step not yet run: when a settled step's cancel
window ends, and before the step is handed to whatever runs it, Agent Harbor
selects the step's capability and resolves the effect again. If it is no longer
`unattended`, the step returns to `Pending` and is routed to a person; if it is
`denied`, it is rejected with the note "denied by policy, revision N". A
pending request whose capability becomes `denied` is rejected the same way.
Nothing is sent in either case.

### APR-AREQ11: One policy record per workspace, readable by the gateway, changed field by field `[status:approved]`

**Per workspace.** The workspace policy is kept per workspace: the workspace a
session runs in, the same one a connector proposal of that session is held in
(Department-SaaS-Connectors.md § Approval Proposals). A workspace with no policy
of its own uses its tenant's, and the policy record each tenant has today
becomes that tenant default. Granting, settling and routing a step all read the
policy of the step's workspace, and `org.change` for a workspace policy is
checked against that workspace's org configuration.

**An agent reads its own effective policy.** The full policy, with its profiles,
templates, limits and audit trail, is read only by people. A session's own
agent credential, and the Connector Tool Gateway acting for it, may read the
session's **effective** policy: for each step capability, and for each
capability and tier of the session's connector tools, the effect in the
`session` context, where it came from (entry, preset or cap) and the policy
revision. It shows no remaining budget, no other session's grants and no audit
entries. Every server answer to the gateway, the effective-policy read and the
answers about held steps, carries the current policy revision, so a gateway
notices a change at its next exchange with the server. The server's own
resolution decides every step it holds or settles; a gateway's copy decides
only steps that run inside the session.

**Changes never erase what the client did not send.** Setting a policy replaces
only the fields the request names; a field the request leaves out keeps its
value, so a client that predates a field cannot erase it. An entry is changed
or removed one at a time with a merge patch, and every write may name the
revision it was based on; a write based on an older revision is refused with
`409 Conflict`, so two admins cannot overwrite each other unseen.

**Surfaces.**

- REST, additive under [REST-Service/API.md](REST-Service/API.md) HCC-AREQ3,
  with the server capability `capability-policy.effects` (HCC-AREQ2):
  - `GET /api/v1/capability-policy` gains `?workspace=<id>`, and per scope
    `preset`, `effects` and `revision` (`cap` for the organization scope);
  - `PUT /api/v1/capability-policy/{scope}` keeps every field the body leaves
    out, and accepts `If-Match` with the revision;
  - `PATCH /api/v1/capability-policy/{scope}` takes a JSON merge patch
    (`application/merge-patch+json`), in which `null` removes an entry;
  - `GET /api/v1/capability-policy/presets` lists the presets and their
    entries;
  - `GET /api/v1/capabilities` lists the registry (name, family, class, bundle,
    refines, default cancel window, the limit fields that apply), and with
    `?workspace=<id>` each capability's effective effect per context and tier
    and its source;
  - `GET /api/v1/sessions/{id}/capability-policy` serves the session's
    effective policy, to the session's own agent credential or a person;
  - `POST /api/v1/capability-policy/{scope}/preview` takes a merge patch and
    changes nothing: it answers the effects the change would alter, computed by
    the server's own resolution, and whether saving it needs the APR-AREQ6
    confirmation; the WebUI's review step before a save shows this;
  - `GET /api/v1/capability-policy/{scope}/pending-settlements` lists the
    pending requests the policy in force would settle, and `POST` settles only
    those the caller selects, each taking exactly what approving that request by
    hand takes (the capability, the spend envelope and the APR-AREQ6
    confirmation for that request) and recorded as the caller's own approval
    (APR-AREQ10's "settle the N pending requests");
  - the preview and the pending settlements need the person credential and
    refuse an agent credential (manager, 2026-11-24);
  - a step refused by `denied` is `403` with problem type `capability-denied`,
    naming the capability and the key.
- CLI: `ah capabilities list [--family F] [--class K] [--json]` and
  `ah capabilities policy show [--scope org|workspace] [--workspace ID]
[--json]`, which shows the preset, the entries, the cap and each capability's
  effect with its source. The CLI shows who settled each request (`person`,
  `grant:<id>` or `policy:<id>@<revision>`). The CLI only reads the policy; it
  has no command that changes it, and points to the WebUI page instead.
- WebUI, **Settings → Capability policy**: the preset picker; a table by family
  with one row per capability (one per tier where its tiers' effects differ)
  and `Session` and `Trigger` columns showing the effective effect and its
  source, with the workspace `defaults` of APR-AREQ4 shown in the same table;
  changing the policy, which is done here and not from the CLI; editing an entry, its limits and its cancel
  window; a review step that lists every capability whose effect would change
  before the save; the APR-AREQ6 confirmation when a `spend` or `binding`
  capability would become `unattended`; and the audit trail. Request and
  proposal cards show "Settled by policy" with the revision and key, or
  "Settled by grant", the countdown of the cancel window and a Cancel action
  during it. Department-SaaS-Connectors.md adds the connector-specific columns
  and badges.

### Retired APR-AREQ12 to APR-AREQ15

A retired requirement keeps its heading, the title it had and the reason it
was retired, so its ID stays greppable; the ID is never reused.

> OPERATOR DIRECTION (2026-12-15, relayed by the manager in Note 1455, the
> answer to question 3 of the local app connections plan): "REMOVE the
> decision-key code now (enrol/revoke/decide, the challenge routes, the Linux
> broker's decision service and its NixOS option, the macOS Secure Enclave
> store, their owner-only key files), with APR-AREQ12–15 turned into 'Was …'
> stubs."

Approval decisions from a local front-end app go through APR-AREQ16 and
APR-AREQ17: the person approves the app's connection once, and its decisions
then take effect directly. Approval decisions use no decision key, decision
challenge or decision helper. APR-AREQ6's per-decision confirmation stays for
every caller that is not an approved app (APR-AREQ17). The decision-key code
is to be removed, with the key files it keeps: the `ah approvals front-ends`
and `ah approvals decide` commands, the server's decision-challenge routes
and front-end records, the key-custody broker's decision service with its
NixOS option and polkit action, and the macOS Secure Enclave decision key
store.
A hosted or browser front-end is governed by
[Third-Party Web Integration](../platform/specs/Third-Party-Web-Integration.md).

#### APR-AREQ12: Retired 2026-12-15 `[status:deprecated]`

Was "An operator-trusted front-end decides approval requests itself", with a
decision key in its platform's key store that signed a server challenge only
after the operating system confirmed the person. Superseded 2026-12-13 by
APR-AREQ16 and APR-AREQ17 and retired 2026-12-15, when the operator had the
decision-key code removed (Note 1455).

#### APR-AREQ13: Retired 2026-12-15 `[status:deprecated]`

Was "The person's user reaches the TPM through the `tss` group, with no
privileged helper", for APR-AREQ12's Linux decision key. Retired with
APR-AREQ12: with no decision key, a host needs no TPM access for approvals.

#### APR-AREQ14: Retired 2026-12-15 `[status:deprecated]`

Was "The Linux decision helper lives inside `ah-key-custody`'s broker",
including its owner-only key files (audit SEC-761). Retired with APR-AREQ12:
the broker holds no decision keys.

#### APR-AREQ15: Retired 2026-12-15 `[status:deprecated]`

Was "Agent Harbor's NixOS module installs the polkit action and the helper,
enabled per host". Retired with APR-AREQ12: the module has no decision-helper
option and installs no polkit action for approvals.

### APR-AREQ16: A local front-end app connects only once the person approves it `[status:approved]`

> OPERATOR DIRECTION (2026-12-13, relayed by the manager in Note 1450): "In
> the local mode, agent harbor should have a configurable knob controlling
> whether local connections require auth. If this option is on, clients try
> to connect to agent harbor and a request to connect is registered. It names
> the app and can be answered through a surface in the Agent Harbor app. By
> default it also shows up immediately as a notification and the user can
> approve the request right there in the notification. The default setting
> of Agent Harbor is to require app connections to be approved this way."
>
> OPERATOR DIRECTION (2026-12-15, relayed by the manager in Note 1455, the
> answer to question 1 of the local app connections plan): "Agent Harbor's
> own clients are exempt; only third-party local apps with no credential
> request approval."
>
> OPERATOR DIRECTION (2026-12-16 evening, Note 1511): the operator approved
> APR-AREQ16 to APR-AREQ21 as revised ("Approve"), the paragraphs labelled
> Provisional (SEC-864) included. Asked whether app approval should stay off
> by default on each platform until the safeguards are built and tested
> there, the operator chose "On by default now".

_A paragraph labelled **Provisional (SEC-864)** was drafted on 2026-12-16
from fleet-review-2's review and audit SEC-864 (Notes 1496, 1498, 1502 and 1509) and approved by the operator with the rest; the label records where it
came from. A paragraph labelled **Approved (SEC-864, operator,
2026-12-17)** was proposed after that review (Note 1523 and later) and
approved by the operator on 2026-12-17 ("Approve all", Note 1527)._

**Outcome.** A local Agent Harbor server has a setting that decides whether a
local front-end app must be approved before it connects. It is on by
default. With it on:

- An app that connects without an approval registers a **connection
  request** that names the app. The server gives the app nothing else until
  the person decides.
- The person approves or rejects the request on a surface in the Agent
  Harbor app. By default the request also appears at once as a notification,
  and the person can approve or reject it right there.
- An approved app receives a credential of its own and presents it on every
  later connection, with no new request. The person sees the approved apps in
  the Agent Harbor app and can revoke one. A revoked app's next connection
  registers a new request.

With the setting off, a local connection needs no approval.

Agent Harbor's own clients never register a connection request: the `ah`
CLI, the TUI, the Agent Harbor desktop app and the WebUI connect with the
credentials they already hold. Only a third-party local app that presents no
credential is asked to connect this way.

**Provisional (SEC-864): the guards ship with the feature.** APR-AREQ16 and
APR-AREQ17 hold only together with APR-AREQ20 (no agent connects as an
approved app) and APR-AREQ21 (no self-approval). The setting stays on by
default, as the operator decided on 2026-12-16. Where APR-AREQ20's check is
unavailable, approving apps is unavailable on that platform (APR-AREQ20).

**Approved (SEC-864, operator, 2026-12-17): the same release.** Both guards are implemented and
tested in the same release that turns app approval on, and no build offers
app approval without them (audit-mgr's standing condition, Note 1516).
macOS has no APR-AREQ20 check yet, so there the setting cannot be turned on
until that check exists (APR-AREQ20).

**Approving a connection needs the person's confirmation.** Approving an
app's connection always asks for the person's per-decision operating-system
confirmation (APR-AREQ6), from the Agent Harbor app, the WebUI or the
notification.

**Approved (SEC-864, operator, 2026-12-17): the UI credential and rejections.** Holding Agent
Harbor's UI credential is not enough to approve a connection. Rejecting a
request needs no confirmation, because a rejection fails safe: at worst a
malicious local process rejects a legitimate app's request, and the app
simply asks to connect again; no app gains anything by it (audit-mgr, Note
1525). The request's record keeps who rejected it (the caller's verified
identity and the credential it presented), and the app may ask again at
once.

> OPERATOR DIRECTION (2026-12-17, Note 1523; SEC-864, D12): approving a
> connection request needs the person's per-decision system confirmation
> (password or Touch ID), including when approved from the notification. The
> operator chose "Yes, confirm app approvals": "Approving an app's connection
> always asks for your system confirmation, from the Agent Harbor app, WebUI
> or notification."

**Provisional (SEC-864): what names the app.** The request names the app by
the identity the server verified (APR-AREQ18). The name the app declares is
shown only marked as the app's own claim.

**Approved (SEC-864, operator, 2026-12-17): own clients by credential.** An Agent Harbor client is
exempt because it presents a credential Agent Harbor issued to it: the UI
credential the daemon gives its own desktop app and WebUI, access to the
daemon's control socket for the `ah` CLI and the TUI, or the credentials
Agent Harbor gives an agent session for `ah` inside it (APR-AREQ20). It is
never exempt because of a name it declares. A caller that presents no such credential is
a third-party app, whatever it calls itself.

**Provisional (SEC-864): listing and revoking.** The approved apps are listed
in both the Agent Harbor app and the WebUI. Each entry shows the app's
verified identity, when it was approved and by whom, and when it last
connected, and has a Revoke action. A revocation takes effect on the app's
next call.

**Provisional (SEC-864): with the setting off.** No local app is approved,
and APR-AREQ6 applies in full to every decision: the person credential and
the per-decision operating-system confirmation. A local app that holds
neither cannot decide a request.

**Rationale.** An app on the person's machine acts with the person's
authority, so the person decides, once and visibly, which apps get it.

**Observed:** with the setting at its default, a local front-end app's first
connection appears as a request naming the app, both in the Agent Harbor app and as a
notification. Until the person approves it, the app can read and decide
nothing. Approved from the notification, the app then connects without a new
request. With the setting off, the same app connects with no request.
_Provisional (SEC-864):_ the request shows the app's verified identity; the
approved app appears in the approved apps of both the Agent Harbor app and
the WebUI, and once revoked there its next call is refused; a process that
declares an Agent Harbor client's name but presents no Agent Harbor
credential registers a request like any other app.
_Approved (SEC-864, operator, 2026-12-17):_ approving a connection request from the Agent Harbor app, the WebUI or the
notification raises the operating-system confirmation and takes effect only
once the person confirms; a caller holding the UI credential that approves
without the confirmation, an `ah` client in an agent session among them, is
refused, and the app stays unapproved. A mutant that approves a connection
without the confirmation fails this check. A rejection takes effect without
the confirmation, its record names who rejected it, and the app's next
connection registers a new request.

### APR-AREQ17: An approved local front-end app's approval decisions take effect directly `[status:approved]`

> OPERATOR DIRECTION (2026-12-13, relayed by the manager in Note 1450), asked
> "Once [a local front-end app] is an approved app, how should individual
> approval requests be decided from it?", chose "Trust approved apps": "Once
> you approve [a local front-end app]'s connection, its Approve and Reject
> take effect directly, with no per-decision OS prompt." (The bracketed words
> replace the app's name in the operator's words.)

**Outcome.** On a local server, an approval-request decision that an approved
app (APR-AREQ16) sends with its app credential takes effect directly. No
operating-system confirmation and no decision key is asked for. The
request's record names the app beside the person who approved it. A decision
from an app that is not approved, or whose approval was revoked, is refused.
An app's credential, like APR-AREQ6's person credential, is kept where an
agent's sandbox cannot read it. This supersedes APR-AREQ12 for local
front-end apps and APR-AREQ6's per-decision confirmation for them.

**Provisional (SEC-864): only for an approved app.** This holds only while
APR-AREQ16's setting is on, and only for a decision sent with an approved
app's credential. Every other decision needs APR-AREQ6 in full, the person
credential and the per-decision operating-system confirmation: any decision
on a server whose setting is off, and any decision from a caller that is
not an approved app. Even an approved app never decides a request that it,
or a session it started or acts in, raised (APR-AREQ21). An unverified app
(APR-AREQ19) decides with the same power as a verified one, and each of its
decisions shows the unverified warning.

**Approved (SEC-864, operator, 2026-12-17): which decisions need the confirmation.** The
per-decision operating-system confirmation of APR-AREQ6 applies to
**approval requests**: this spec's login and credential approvals, the
outward steps of APR-AREQ1, purchases (APR-AREQ5), the setup-plan approvals
of [Extensions](Extensions.md#the-setup-plan-and-its-operations), and AREQ,
budget and security approvals, which
[FM-AREQ54](Manager-Agent.md#fm-areq54-the-manager-answers-and-approves-inbox-items-with-ah-inbox)
already reserves to the operator. An approval request decided through `ah`,
by anyone, an agent included, needs that confirmation; only an approved app
(this requirement) skips it. A manager agent's answers to questions and
permission gates (`ah inbox answer` and `ah inbox approve`, within its
mandate and the consent rule, FM-AREQ54) are not
approval requests and are unchanged.

<!-- cspell:ignore descisions behald (the operator's words, quoted verbatim) -->

> OPERATOR DIRECTION (2026-12-16 evening, Note 1511), asked about the
> per-decision confirmation for decisions made through `ah`: "What kind of
> requests? I think the specs already describe how the manager agent make
> descisions on the behald of the operator". Shown the scope above, the
> operator answered "Confirm".

**Rationale.** The person already confirmed the app when approving its
connection; asking again for every decision adds a prompt and no protection.

**Observed:** from an approved local front-end app, Approve and Reject decide
an approval request at once, with no operating-system prompt, and the
request's record names the app. The same decision from an app that is not
approved, or after its approval was revoked, is refused with `403`.
_Provisional (SEC-864):_ with APR-AREQ16's setting off, a local app's
decision is refused unless it carries the person credential and the person
confirms it in the operating system's prompt. _Approved (SEC-864, operator, 2026-12-17):_ an `ah`
client deciding an approval request from inside an agent session, sandboxed or not, still
needs the confirmation, while a manager agent's `ah inbox answer` and
`ah inbox approve` on questions and permission gates work as before. A
mutant that skips the confirmation for an `ah` client fails this check.

### APR-AREQ18: A connection request shows what was verified about the app, and its credential is tied to the app's signer `[status:approved]`

> OPERATOR DIRECTION (2026-12-15, relayed by the manager in Note 1455, the
> answer to question 2 of the local app connections plan): "Record the
> verified evidence, show it, and TIE the app credential to the signer: macOS
> team id, Windows Authenticode; unsigned Linux builds fall back to the Nix
> store path."

**Outcome.** The name in a connection request (APR-AREQ16) is only what the
app claims. Beside it, the server records what it verified itself about the
process that connected, and the person sees that evidence wherever the
request is shown, the notification included:

- on macOS, the code signature's team id;
- on Windows, the Authenticode signer;
- on Linux, which has no standard code signing, the build's Nix store path.

The app credential issued on approval is tied to that signer, or on Linux to
that store path. An app with neither is covered by APR-AREQ19. A later
connection presenting the credential is accepted only from a process with
the same signer (or store path), so an update the same signer signed keeps
its approval. A different executable presenting the credential is refused,
and no request is registered for it.

**Approved (SEC-864, operator, 2026-12-17): how the server knows the process.** The identity comes
from the connection itself, never from anything the app sends, and only
from a transport whose peer the kernel records when the connection is made:

- an app connects over a local socket, never over TCP: a Unix socket on
  Linux and macOS, and a Unix socket or a named pipe on Windows. Looking up
  the owner of a loopback TCP connection races with the process exiting and
  its id being reused, so a connection request or app credential arriving
  over TCP is refused;
- the process at the other end and its user come from the kernel's peer
  credentials, taken at connect time and held for the connection:
  `SO_PEERCRED` with a pidfd on Linux, the peer's audit token
  (`LOCAL_PEERTOKEN`) on macOS, and on Windows the client process of the
  pipe or socket, with a handle to it opened while the connection is
  open. A process of another user is refused;
- the resolved path of the process's executable, read through that held
  identity;
- its signer or store path, as above. A hash (APR-AREQ19) is of the image
  the process is running, read through the process itself (on Linux,
  `/proc/<pid>/exe` of the held pidfd's process); where the platform cannot
  read the running image, the server hashes the file at the resolved path
  and refuses the connection when that file is not the one the process has
  mapped (a different file identity or modification since the process
  started).

**Provisional (SEC-864): the tie names the executable.** A signer alone is
not the tie, since a signer signs many programs:

- on macOS, the team id with the app's bundle identifier, or its path for
  an executable outside a bundle;
- on Windows, the Authenticode signer with the executable's path;
- on Linux, the store path, which already names one build.

An update keeps its approval only while all of these match. When the peer
process is an interpreter or runtime running the app's code (a shell,
Python, Node.js, a JVM), what the server can verify is the interpreter, not
the app: such an app is tied to the interpreter and the hash of the script
it runs (APR-AREQ19, the operator's decision of 2026-12-16).
_Approved (SEC-864, operator, 2026-12-17):_ the server takes the script from the process's real
argument vector as the operating system records it (on Linux,
`/proc/<pid>/cmdline` of the held process), never from anything the app
sends, and refuses when it cannot tell which file the interpreter runs. A
hash-tied app run by an interpreter falls under APR-AREQ19's path rule as
well: the interpreter's and the script's paths.

**Provisional (SEC-864): what the prompt shows.** The approval prompt, the
notification and the approved apps show the resolved executable path and
the signer's name with its team id or Authenticode subject (or the store
path). The declared name appears only marked as the app's own claim.

**Provisional (SEC-864): checked on every use.** The tie is mandatory. The
server checks it again on every call that presents the credential, not only
when a connection opens; any mismatch refuses the call.

**Rationale.** Once an app is approved its decisions take effect directly
(APR-AREQ17), so the connection approval is the person's only check. Any
process of the same user can claim any app's name; the verified signer is
what the person actually approves, and the credential must not work for
anything else.

**Observed:** a connection request shows the app's claimed name and, beside
it, the verified signer (a team id on macOS, the Authenticode signer on
Windows, the Nix store path of an unsigned Linux build). After approval, a
different executable presenting the approved app's credential is refused.
_Provisional (SEC-864):_ the prompt shows the resolved path and the signer's
name; a process of another user, or a different program from the same
signer, presenting the credential is refused; _Approved (SEC-864, operator, 2026-12-17):_ a
connection request or app credential arriving over loopback TCP is
refused, and a process whose executable on disk was replaced after it
started is refused; an app run by an interpreter is tied to the
interpreter and its script's hash, and a changed script needs a new
approval.

### APR-AREQ19: An app with nothing verified is tied to its executable's hash, or approved as unverified with a standing warning `[status:approved]`

> OPERATOR DIRECTION (2026-12-16, relayed by the manager in Note 1493), asked
> "What happens to a local app that has no signature (macOS or Windows), or a
> Linux build outside the Nix store, so nothing verified can be tied to it?
> And on Linux, which code signing counts as a 'signer', since Linux has no
> standard?": "Fallback to hash and allow the user to opt-into unverified app
> which always shows a visual warning"
>
> OPERATOR DIRECTION (2026-12-16, asked by the manager how an unverified
> app's credential is tied, given audit SEC-864), chose "Weakly tied, always
> warned": "An unverified app is still bound to its process owner and exact
> program path, re-checked every use, with the permanent warning. Moving or
> replacing the program needs re-approval."
>
> OPERATOR DIRECTION (2026-12-16 afternoon, on the APR-AREQ16 to 21 final
> text, Note 1506), on interpreted apps, chose "Hash the script too": the server also hashes the script the interpreter runs, and
> the binding is the interpreter plus the script. On merging the hash-tied
> and unverified cases: "The opt-in unverified doesn't name a hash, so the
> executable/script can be modified freely once approved"; asked to keep the
> opt-in hash-free (owner and path, re-checked each use, always warned) with
> the opt-in refused for a program whose path is sandbox-writable or inside a
> workspace, and the hash-tied case separate, chose "Yes, hash-free with the
> path rule".

**Outcome.** When the server can verify neither a signer nor a Nix store
path for the connecting process (APR-AREQ18), as for an unsigned macOS or
Windows app or a Linux build outside the Nix store:

- The connection request shows the hash of the app's executable as its
  evidence, and the credential issued on approval is tied to that hash. A
  later connection presenting the credential is accepted only from an
  executable with the same hash, so any update of the app needs a new
  approval. For an app run by an interpreter, the server also hashes the
  script the interpreter runs, and the credential is tied to both the
  interpreter and the script.
- The person may instead approve the app as **unverified**. The approval is
  a separate, explicit choice, never the default. Its credential is bound to
  the process owner and the exact program path (for an app run by an
  interpreter, the interpreter's and the script's), checked again on every
  use. It names no hash, so the program can be modified in place once
  approved; moving it to another path needs a new approval. (The operator's
  later answer governs here: replacing the program at the same path no
  longer needs a new approval.) The opt-in is refused for a program whose
  path, or any directory on it, an agent sandbox can write, or that lies
  inside a workspace.
- Wherever an unverified app is shown, a visual warning says that it is
  unverified: its connection request and notification, the list of approved
  apps, and the record of every decision it makes. The warning cannot be
  dismissed while the app stays approved.

The unverified opt-in names no hash by the operator's decision (2026-12-16
afternoon, Note 1506), so audit-mgr's condition that it bind the
executable's content hash is not part of this requirement. The operator
confirmed on 2026-12-16 evening (Note 1511) that the later answer governs:
a change in place keeps the approval, and a different path needs a new
one.

**Provisional (SEC-864): audit-mgr's other conditions on the unverified
opt-in (Notes 1502 and 1509).**

- A different owner or path makes the credential unusable until the person
  approves the app again.
- The path rule is wider than the operator's: the opt-in is refused when
  the executable, or any directory on its path, can be written by anyone
  other than its owner or by an agent sandbox, or lies inside a workspace.
  The rule is checked again on every use, so a path that later becomes
  writable that way stops working until the person approves the app again.
- For an app run by an interpreter, the path rule applies to the script's
  path as well as the interpreter's.
- Only the person makes the opt-in, in the Agent Harbor app or the WebUI,
  confirmed with APR-AREQ6's person credential and operating-system
  confirmation. An app never makes it, and the notification's actions do not
  offer it: they open that surface instead.
- The warning, at the approval prompt and on every decision the app makes,
  says plainly that the app is UNVERIFIED and that the program at that path
  can be changed after approval and keep this permission.
- An unverified app decides with the same power as a verified one
  (APR-AREQ17).

**Rationale.** Without a signer or a store path, the executable's hash is
the one thing the server can verify, at the cost of approving every update
again. A person who accepts the risk can approve the app anyway, but it is
never shown as if it had been verified.

**Observed:** an unsigned app's connection request shows its executable's
hash. Approved that way, the same app keeps connecting until its executable
changes, and is then asked to connect again. Approved as unverified instead,
its request, its entry in the approved apps, its notifications and its
decision records all show the unverified warning, and the same executable
moved to another path, or run by another user, is refused.
An unverified app modified in place keeps its approval, with the warning.
The opt-in is refused for a program inside a workspace or in a directory an
agent sandbox can write. A hash-tied app run by an interpreter is asked to
connect again once its script changes.
_Provisional (SEC-864):_ the notification offers no unverified opt-in. The
opt-in is refused for a program, or a script, in a directory another user
can write; an approved unverified app whose directory becomes writable by
an agent sandbox is refused on its next call; and the warning at approval
and on each decision says the app is UNVERIFIED and can be changed while
keeping its permission. A mutant that skips the per-use re-check fails
these tests.

### APR-AREQ20: No agent connects as an approved app `[status:approved]`

> OPERATOR DIRECTION (2026-12-16 afternoon, on the APR-AREQ16 to 21 final
> text, Note 1506): "Can you clarify the intention that connections from
> agents are not accepted? I definitely want the manager
> agents to use the agent harbor API - this is already described in the
> specs". Asked to rename this requirement "No agent connects as an approved
> app", to say that agents' ordinary API use through Agent Harbor's own
> clients is unaffected, and to keep the refusal for agents posing as
> approved apps, the operator chose "Yes, narrow it like that".

_Drafted 2026-12-16 from audit SEC-864 (Notes 1496, 1498, 1502, 1506 and 1509) and approved by the operator with APR-AREQ16 to APR-AREQ19 on
2026-12-16 evening (Note 1511); they hold only together with it._

**Outcome.** Agents keep using Agent Harbor's API as they do today, through
Agent Harbor's own clients and the credentials those hold: `ah` and the
session's credentials, exempt under APR-AREQ16, as
[Manager-Agent](Manager-Agent.md) describes for manager agents. This
requirement does not touch that. What it refuses is an agent's process
registering as, or presenting the credential of, an approved app: a
connection request, or any call presenting an app credential, is refused,
and no request is registered for it, when the peer process (APR-AREQ18):

- descends from a process Agent Harbor started for an agent;
- or arrives from inside a virtual machine or a container that Agent Harbor
  runs for an agent.

_Approved (SEC-864, operator, 2026-12-17):_ these two bullets reword the approved text's
bullets (which named the supervisor's records, the cgroup, a Job Object, the
sandbox SID and host-side forwarders inside them); how the server tells is
the next paragraph.

**Approved (SEC-864, operator, 2026-12-17): how the server tells.** It judges only from the
following, never from anything the caller sends:

- the agent supervisor's records of the processes it started, and their
  descendants;
- on Linux, the agent's cgroup or any cgroup below it;
- on Windows, the sandbox SID in the process's token
  (`ah_sandbox_windows::state_hiding::hidden_sid`) or an Agent Harbor
  AppContainer. Agent Harbor does not place agent processes in a Job Object
  today; one that does is to be built, and it does not cover a process an
  agent has started outside it through a system broker (the Task Scheduler,
  WMI, a COM server or a service), which none of these marks;
- on any platform, Agent Harbor's own networking into a guest or container:
  today a guest session forwards only the guest's SSH port in and nothing
  out to the host, so no app connection can arrive that way; a forward out
  that is added later carries this refusal with it.

**Approved (SEC-864, operator, 2026-12-17): what this does not cover.** A process an agent starts
through a broker, or any unsandboxed agent's process outside these marks,
is not attributed. For a **new** approval, the confirmation that approving
a connection needs (APR-AREQ16, decided 2026-12-17) still stops such a
process from getting a program it controls approved. It does not protect an
app that is **already approved**: on Linux and Windows, such a process can
read an approved app's credential, or run its own code inside that app's
executable (for example through an injected library), and decide approval
requests with that app's power, with no confirmation. The operator
decided on 2026-12-17 how this risk is handled (APR-AREQ22).

_Provisional (SEC-864, Note 1509):_ an approved app's credential is stored
outside every agent sandbox's readable roots, and Agent Harbor's own
clients are exempt under APR-AREQ16 by the credential they present, never
by a client name.

Where the server cannot establish a peer's ancestry reliably, approving
local apps is unavailable on that platform: the setting cannot be turned
on, no app can be approved, and APR-AREQ6 applies in full (APR-AREQ16). On
macOS this holds until it has such a check.

**Rationale.** An approved app's decisions take effect directly
(APR-AREQ17), so an agent that could register as an app, or present an
app's credential, could approve its own requests.

**Observed:** a manager agent's `ah` calls to Agent Harbor's API work as
before. An agent's process, or a process it started, that sends a connection
request or presents a copied app credential is refused, and no request
appears to the person. The same
executable run by the person outside any agent registers as usual. On
macOS, the setting cannot be turned on. _Provisional (SEC-864):_ a
sandboxed agent cannot read a stored app credential.

### APR-AREQ21: An app never approves for itself `[status:approved]`

_Drafted 2026-12-16 from audit SEC-864 (Notes 1496, 1498 and 1502) and
approved by the operator with APR-AREQ16 to APR-AREQ19 on 2026-12-16
evening (Note 1511); they hold only together with it._

**Outcome.**

- Each approval request records what raised it: its session and, when that
  session was started by an app or is driven through an app's credential,
  that app. A decision on that request sent with that app's credential is
  refused, even when the app is approved. The person decides it from Agent
  Harbor's own app or WebUI, or from another approved app.
- An app credential never decides a connection request, the app's own or
  another app's, and never makes the unverified opt-in (APR-AREQ19). Those
  are the person's, from Agent Harbor's own surfaces.

**Rationale.** An approval is the person's check on a step; an app that
could approve what it asked for, or approve itself or another app, would
make the check its own.

**Observed:** an approved app that starts a session whose agent raises an
approval request cannot decide that request: Approve and Reject from it are
refused with `403`, and the request stays open. Another approved app, or
the Agent Harbor app, can decide it. An approved app that calls the
connection-request decision route, for itself or another app, is refused
with `403`.

### APR-AREQ22: App approval ships on Linux and Windows, with its open risk documented `[status:approved]`

> OPERATOR DIRECTION (2026-12-17, Note 1527), asked how to handle the risk
> that, on Linux and Windows, an agent process Agent Harbor cannot trace
> could use an already approved app's credential or program and decide
> login requests with no confirmation (APR-AREQ20, "what this does not
> cover"): "Ship on windows and Linux, but document the risk and work
> towards ways to enhance the security"

**Outcome.**

- App approval (APR-AREQ16 to APR-AREQ21) ships on Linux and Windows, with
  the guards of APR-AREQ20 and APR-AREQ21. macOS stays as APR-AREQ20 says:
  the setting cannot be turned on there until its check exists.
- The open risk is documented plainly, in this spec and in the user
  documentation of app approval: on Linux and Windows, an agent process
  Agent Harbor cannot attribute to an agent (one started through a system
  broker, or belonging to an unsandboxed agent) can use an already approved
  app's credential, or run its own code inside that app's executable, and
  decide approval requests with that app's power, with no
  operating-system prompt.
- Hardening is future work, tracked in
  internal issue record: an approved app's
  credential is to be held where only the verified, unmodified process can
  use it. It has its own milestone in the plan for these requirements.

**Rationale.** The operator chose to ship "Trust approved apps" on Linux and
Windows now rather than hold it back, with the person told plainly what it
does not protect against, and with the gap closed over time.

**Observed:** the user documentation of app approval states the risk in the
words above, and the hardening issue and its milestone exist and are open.

## Cross-References

- [Session-Lifecycle](Session-Lifecycle.md) — the `Session` park/resume seam and
  `Session::deliver`; `LoginRequired` is a new lifecycle event alongside
  `SessionAwaitingInput` / `AgentQuestion`.
- [Agent-Question-Automation](Agent-Question-Automation.md) — the synchronous
  blocking-request precedent (`await_question`) that `await_login` mirrors.
- [Notification-Routing](Notification-Routing.md) — the `webui_inbox` sink and
  inbox state machine that route the login card.
- [WebUI-PRD](WebUI-PRD.md) — the Input-Required inbox, blocked-bucket cards, and
  the `content_dir` iframe precedent for embedded card UI.
- [Browser-Automation/Session-Acquisition](../milestones/Browser-Automation/Session-Acquisition.milestones.org)
  and [Browser-Automation/README](Browser-Automation/README.md) — the
  fast-path acquisition workflow and remote-display transports this reuses.
- [Agent-Browsers/Agent-Browser-Profiles](Agent-Browsers/Agent-Browser-Profiles.md)
  — the Login Acquisition Workflow whose interactive tail this spec redefines as
  a durable Inbox task.
- [Feedback](Agent-Feedback.md) — the request record and REST resource this
  resource mirrors.
