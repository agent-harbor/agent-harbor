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
browser surface owned by the request** — a surface that is alive for exactly as
long as the request is open. When the existing `verifyLogin` detector observes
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
- Guarantee the login **browser surface is alive for exactly as long as the
  request is open** — no `AH_LOGIN_TIMEOUT_SECS`, no child-exit race, no window
  that expires while the login is still needed.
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
Card), backed by `FeedbackInbox.tsx`, routed through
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
| `Pending`   | Login is needed and not yet completed. **The browser surface is alive.** The requester is blocked.                                                                                        |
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
resumer once the request completes, with no login-specific restart machinery.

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

**Normative decision 3 — browser lifetime = request lifetime.** The surface is
**owned by the request** and is alive for exactly as long as the request is
`Pending`. There is:

- **no `AH_LOGIN_TIMEOUT_SECS`** governing when the window dies — the login
  window's lifetime is bound to the request, not a clock;
- **no child-exit race** — the request, not a child process's exit, decides
  teardown;
- **no global state file** deciding a single active login.

This is the explicit fix for the current failure mode where the browser window
expired while the login was still needed. The surface is created when the
request enters `Pending` and torn down on any terminal transition
(`Completed` / `Expired` / `Withdrawn`).

**Normative decision 4 — per-request, request-id-keyed registry.** The single
global `ah-remote-view-state.json` (one session at a time) is replaced by a
registry keyed by `LoginRequest.id`. Each request owns its own surface entry —
its `DisplaySession`/window handle, its `wayvnc`/`noVNC` endpoint, its
`/novnc/` proxy scope. Concurrent login requests (different providers, or the
same provider across tenants) never collide.

**Per-request authorization.** Only the request `owner` — via their
authenticated WebUI session — may drive the login surface. The loopback binding
and the same-origin WebUI `/novnc/` proxy are retained, but scoped to the
request: the proxy path embeds/enforces the request id, and access is checked
against the request `owner`. A surface is never globally reachable.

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
stays `Pending` (surface alive) while the requester is waiting. It transitions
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
  one tenant's login surface is never reachable by another. The registry key is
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
undone, Agent Harbor checks whether the session holds the capability for it
(APR-AREQ4). If it does not, the agent raises an **approval request** and waits
for the decision. Such steps include solving a site's captcha through a solver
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
templates, and an expiry. Nothing is granted by default. Two layers decide
what a session holds: a workspace policy sets the ceiling and the defaults for
its sessions, and each session can be narrowed, or raised up to the ceiling,
when it is launched or later, usually by naming a capability profile the
operator defined (for example a procurement profile). A grant limited to
message templates covers only messages Agent Harbor renders itself from an
approved template and the field values the agent supplies; text the agent
writes, even if it names a template, is not covered. Organization policy can
cap what may be granted at all ([Organizational-Context](Organizational-Context.md)).
Grants are listed where the person can revoke them, and each use is audited.

A granted step is announced in the inbox and waits a cancel window before it
happens; the person can cancel it there. The window is configurable per
capability. A window of `0` is a valid setting, never the default: the step
happens at once and is not announced in the inbox (it is still audited).

☐ _Proposed, approval pending (2026-11-16, Department SaaS Connectors decisions
P and O):_ the list of capabilities also holds the connector capabilities of
[Department-SaaS-Connectors.md → Capabilities and Grant Bundles for Connector Tool Calls](Department-SaaS-Connectors.md#capabilities-and-grant-bundles-for-connector-tool-calls)
(`cms.draft.create`, `contracts.send`, …), each with a bundle (the category a
person needs) and a class. A session can be granted only a connector
capability of class `draft`, and the policies and grant requests refuse the
others. When such a grant covers a held connector call, the call is settled by
the grant: it is announced, waits the cancel window and is audited as a use of
the grant. Granting a capability, and approving a request whose step needs one,
requires a person who holds the capability
([Organizational-Context.md → Capabilities and grant bundles](Organizational-Context.md#capabilities-and-grant-bundles-proposed)),
directly, through a grant bundle or through its category, rather than only
the category.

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
