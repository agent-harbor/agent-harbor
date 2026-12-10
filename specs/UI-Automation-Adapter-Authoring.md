---
title: UI-Automation Adapter Authoring
status: Draft
last_updated: 2026-06-07
---

# UI-Automation Adapter Authoring

## Summary

This document is the practical guide for writing
[AMPA](Agent-Messaging-and-Presence-Adapters.md) adapters that drive a
real client UI (browser or desktop) as if they were a human user,
rather than calling a network's official API. It applies to adapters
that declare `adapter_class: ui_automation` in their AMPA v1.1
manifest.

UI-automation adapters compose two AH primitives:

- [Browser Automation](Browser-Automation/README.md) (`ah browser`)
  for web clients (Mastodon, Bluesky, Reddit, Twitter/X, LinkedIn,
  Threads, browser-based chat clients).
- [Computer Use](Computer-Use/Computer-Use.md) (`ah desktop`) for
  native clients (iMessage on macOS, Signal Desktop, WeChat Desktop,
  KakaoTalk Desktop).

The adapter is a small process that speaks AMPA on stdio/WebSocket to
the host and uses the primitive to drive the platform UI. Most of the
"hard" work (human-cadence typing, mouse motion, CDP screencast,
RustDesk handoff) lives in the primitives. The adapter focuses on:

- Mapping platform-specific DOM / accessibility events to AMPA
  `inbound/message`, `inbound/thread_event`, etc.
- Mapping AMPA `outbound/send` to platform-specific UI actions.
- Emitting `inbound/human_attention` when the platform demands a
  human (CAPTCHA, 2FA, ToS prompt, account flagged).

Reference adapters that follow this guide: Mastodon, Bluesky,
Threads, Reddit, Twitter/X, LinkedIn, iMessage, Signal Desktop,
WeChat Desktop, KakaoTalk Desktop.

## Goals

- Provide a single repeatable pattern for any new platform.
- Concentrate platform-specific code in the adapter; concentrate
  detection-resistance and reliability primitives in the AH host.
- Make adapter authorship a small, well-bounded effort —
  typically one engineer-week for a clean web client, two to four
  weeks for a native desktop client with accessibility quirks.
- Make compliance (ToS prompt on install, identity scoping, rate
  defaults) impossible for an adapter author to omit by accident.

## Non-Goals

- Defining the AMPA protocol itself (see
  [Agent-Messaging-and-Presence-Adapters.md](Agent-Messaging-and-Presence-Adapters.md)).
- Re-specifying the browser / desktop primitives (see those documents).
- Replacing the Delegated Agent layer
  ([Delegated-Agent-Layer.md](Delegated-Agent-Layer.md)) — adapters
  are agnostic to whether the agent talking through them is a
  delegated agent or a manager agent.
- Defining ToS or legal-acceptance policy beyond the install-UI
  contract; that is per-tenant legal review.

## Relationship to AMPA v1.1

A UI-automation adapter is an AMPA adapter — it implements the same
init/inbound/outbound/fetch/binding/credential/tool/lifecycle/health
method namespaces. The differences are encoded in capability fields:

| Capability                    | Value for UI-automation adapter                                                                                                                                                                                 |
| ----------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `adapter_class`               | `ui_automation`                                                                                                                                                                                                 |
| `required_executor_features`  | `[{ name: "browser.automation", version_req: ">=1.0" }]` or `[{ name: "desktop.automation", version_req: ">=1.0", attribute_constraints: [{ kind: "Equals", key: "os", value: "macos" }] }]` for iMessage, etc. |
| `requires_browser_profile`    | `true` for browser-based adapters; sets a profile-picker form field in install UI                                                                                                                               |
| `requires_desktop_session`    | `true` for desktop-based adapters                                                                                                                                                                               |
| `requires_human_bootstrap`    | `true` — first-time login is human-driven                                                                                                                                                                       |
| `may_request_human_attention` | `true`                                                                                                                                                                                                          |
| `session_persistence`         | `cookies_in_profile` for browser; `passwordstore_with_unlock` for desktop                                                                                                                                       |
| `expected_volume`             | `low_marketing` is the default; raise only if the platform clearly supports higher volume                                                                                                                       |
| `terms_of_service_url`        | the platform's ToS / AUP URL                                                                                                                                                                                    |

The host renders a **mandatory compliance prompt** on install if
`adapter_class = ui_automation`. The operator must check a box
("I have reviewed the platform's terms of service and accept
responsibility for the bot account's behavior") before the install
proceeds. This is recorded in `chat_org_installs.install_metadata`
for audit.

## Architecture of a UI-automation adapter

```
┌──────────────────────────────────────────────────────────────────────┐
│  Host (ah-rest-server)                                                │
│                                                                       │
│  AMPA stdio/WebSocket peer                                            │
└────────────────────────────┬────────────────────────────────────────┘
                             │  AMPA messages
                             ▼
┌──────────────────────────────────────────────────────────────────────┐
│  Adapter process (per install_session)                                 │
│                                                                       │
│  AMPA SDK         ─── ah-ampa-sdk crate                              │
│  ↓                                                                    │
│  Adapter logic    ─── platform-specific event mapping                │
│  ↑                                                                    │
│  Automation SDK   ─── ah-ampa-ui-adapter-sdk crate                   │
│                       (binds to ah browser OR ah desktop session)    │
└────────────────────────────┬────────────────────────────────────────┘
                             │  RPC to the primitive
                             ▼
┌──────────────────────────────────────────────────────────────────────┐
│  Primitive process (per session)                                      │
│                                                                       │
│  ah browser (Electron + Playwright)    OR    ah desktop (Electron +  │
│                                                Appium + AT-SPI /     │
│                                                NSAccessibility /     │
│                                                UI Automation)        │
└────────────────────────────┬────────────────────────────────────────┘
                             │  CDP / accessibility events / UI actions
                             ▼
┌──────────────────────────────────────────────────────────────────────┐
│  Browser tab or desktop app                                           │
│                                                                       │
│  Mastodon web client | Signal Desktop | iMessage Messages.app | ...   │
└──────────────────────────────────────────────────────────────────────┘
```

### Process model

One adapter process per install session (matches the AMPA default
`per_install_session: true`). The adapter process launches its own
primitive session and holds it for the install's lifetime. Crashes
of the primitive trigger an `inbound/human_attention` of
`kind = account_flagged` only if the crash recurs; transient
restarts are handled silently per the primitive's respawn policy.

### Choosing the primitive

| Platform kind                                         | Primitive    | Why                                                                                               |
| ----------------------------------------------------- | ------------ | ------------------------------------------------------------------------------------------------- |
| Web client                                            | `ah browser` | Persistent Chromium profile, cookie sharing, CDP control.                                         |
| Web client with WebSocket-heavy UI                    | `ah browser` | The Electron host's Chromium handles WebSocket the same as a regular browser; no adapter changes. |
| macOS-native app (iMessage)                           | `ah desktop` | NSAccessibility + Messages.app + Apple ID 2FA flows.                                              |
| Linux/Windows-native (Signal Desktop, Electron-based) | `ah desktop` | Electron exposes accessibility tree; AT-SPI / UI Automation drives it.                            |
| Mobile-only (where no desktop client exists)          | None (defer) | Mobile automation is out of scope for v1; see `Communication-Channels/Deferred/` placeholders.    |

## Adapter SDK (`ah-ampa-ui-adapter-sdk`)

A small Rust crate that bundles common patterns. Most adapters need
≤ 500 lines of Rust + ≤ 800 lines of platform-specific JS scripts
on top of this SDK.

### Surface

```rust
pub struct UiAdapter {
    install_id: ChatOrgInstallId,
    primitive: Primitive,
    inbound_tx: mpsc::Sender<InboundMessage>,
}

pub enum Primitive {
    Browser(BrowserSession),
    Desktop(DesktopSession),
}

impl UiAdapter {
    pub async fn connect(config: AdapterConfig) -> Result<Self, Error> { ... }
    pub async fn run(self) -> Result<(), Error> { ... }
    pub async fn shutdown(self) -> Result<(), Error> { ... }
}

pub struct BrowserSession { ... }
impl BrowserSession {
    pub async fn navigate(&self, url: &str) -> Result<()>;
    pub async fn evaluate<R>(&self, script: &str) -> Result<R> where R: DeserializeOwned;
    pub async fn observe_dom(
        &self,
        selector: &str,
        observer: impl Fn(DomMutation) -> Option<InboundMessage> + Send + 'static,
    ) -> Result<DomObservationHandle>;
    pub async fn type_with_cadence(&self, locator: &str, text: &str, opts: TypingCadenceOpts) -> Result<()>;
    pub async fn click_with_motion(&self, locator: &str, opts: MouseMotionOpts) -> Result<()>;
    pub async fn screenshot(&self) -> Result<Vec<u8>>;
    pub async fn request_human_attention(&self, opts: RequestHumanAttentionOpts) -> Result<ResponsePayload>;
    pub async fn cdp_screencast_url(&self) -> Result<String>;
}

pub struct DesktopSession { ... }
impl DesktopSession {
    pub async fn get_tree(&self, app: Option<&str>) -> Result<AccessibilityNode>;
    pub async fn find_elements(&self, query: ElementQuery) -> Result<Vec<AccessibilityNode>>;
    pub async fn do_action(&self, path: &str, action: &str, value: Option<&str>) -> Result<()>;
    pub async fn type_with_cadence(&self, text: &str, opts: TypingCadenceOpts) -> Result<()>;
    pub async fn click_with_motion(&self, coord: (i32, i32), opts: MouseMotionOpts) -> Result<()>;
    pub async fn wait_for(&self, condition: WaitCondition, timeout: Duration) -> Result<()>;
    pub async fn request_human_attention(&self, opts: RequestHumanAttentionOpts) -> Result<ResponsePayload>;
    pub async fn rustdesk_url(&self) -> Result<String>;
}
```

The SDK is the same shape for browser and desktop; only the action
verbs differ. The `request_human_attention` and screencast-URL
methods are present on both; the SDK populates the
`visual_handoff_url` automatically when constructing the
`inbound/human_attention` notification.

_Proposed ([AMPA § 10.7](Agent-Messaging-and-Presence-Adapters.md#107-handoff-urls-are-bearer-secrets-statusproposed),
`[status:proposed]`, until the operator approves it):_ that URL is a
bearer secret, since whoever opens it drives the bot's signed-in account.
The SDK sends it only in `visual_handoff_url`, never logs or persists it,
and never puts it into a title, a body or `extras`; the host keeps it from
every sink, read and log. The primitive session the adapter drives raises
no handoff of its own.

## Lifecycle of a UI-automation adapter

### 1. Initial install

1. Operator installs the adapter via the host WebUI. Manifest's
   `install_form_schema` includes `agent_browser_profile_id` (or
   `desktop_session_id`) as a required field.
2. ToS compliance prompt rendered, operator confirms.
3. Host saves the install. No session spawns yet.

### 2. First-time login (human bootstrap)

The adapter declares `requires_human_bootstrap: true`. The host
exposes a "Bootstrap" action on the install:

```
POST /api/v1/chat-installs/{id}/bootstrap
```

This action:

1. Spawns the adapter process and its primitive session in
   "interactive" mode.
2. The adapter navigates to the platform's login URL.
3. The adapter calls `request_human_attention` with
   `kind: login_expired`, returning the CDP screencast / RustDesk
   URL to the operator via Notification Routing.
4. The operator opens the URL in a browser tab, completes the login
   (username, password, 2FA, ToS acceptance) interactively.
5. The adapter polls for "logged in" indicators (presence of a known
   DOM element, a session cookie, an accessibility-tree role). When
   observed, the adapter resolves `request_human_attention` and
   updates the profile's `metadata.json` `authenticatedOrigins`
   entry for the platform.
6. The adapter performs a smoke test (loads the home timeline /
   inbox; verifies expected UI elements). On success, the install is
   marked Ready; on failure, the bootstrap reports the error.

_Proposed ([AMPA § 10.7](Agent-Messaging-and-Presence-Adapters.md#107-handoff-urls-are-bearer-secrets-statusproposed),
`[status:proposed]`, until the operator approves it):_ in steps 3 and 4
the URL does not travel through Notification Routing. Every sink the
operator's routes select gets a placeholder and a pointer to the signed-in
inbox; there the operator takes over through a handoff link the host mints
for them on request, which opens the view once, only with the credential
they minted it with, and is refused 60 seconds after it is minted.
Until the host can attest the adapter's view (AMPA § 10.7, HS10), it keeps
none, so steps 3 and 4 cannot hand the view over: every sink and the inbox
get a notice that take-over is unavailable, and `ah adapter inspect` says
why. Before the bootstrap, the operator signs the install's browser profile
in at the host's own desktop instead, in a `--headed` instance of that
profile
([Browser-Command § The durable host and its page](Browser-Automation/Browser-Command.md#the-durable-host-and-its-page)),
and closes the instance. The adapter checks step 5's "logged in" indicators
before step 3, finds them, and skips steps 3 and 4. A desktop install's app
is signed in at its desktop session's own screen.

The bootstrap session is short-lived; once logged in, the adapter
shuts down the interactive primitive and waits to be started in
normal mode.

### 3. Normal operation

The host spawns the adapter process for each operating session:

1. Adapter receives `init/initialize`; declares capabilities; host
   replies with the install's stored config.
2. Adapter starts its primitive (binds to the configured browser
   profile / desktop session).
3. Primitive's profile already has logged-in cookies / desktop app
   already logged-in.
4. Adapter validates session is still logged-in:
   - Browser: navigate to a known-authenticated page; check for
     logged-in indicator. If absent, emit
     `inbound/human_attention { kind: login_expired }`.
   - Desktop: query for an accessibility node only visible when
     logged in.
5. Adapter starts inbound watchers (DOM mutation observers, polling
   loops, or accessibility-event subscriptions).
6. Adapter starts the AMPA event loop; processes outbound requests
   from host.

### 4. Inbound synthesis

The adapter watches for new content. Pattern varies by primitive:

**Browser pattern** — DOM mutation observation:

```typescript
// Adapter's JS-side helper, evaluated in the browser session
await ah.observeDom('div[role="feed"]', mutation => {
  if (mutation.kind !== 'added') return null;
  const article = mutation.node.closest('article[data-id]');
  if (!article) return null;
  return {
    platform_message_id: article.dataset.id,
    author: parseAuthor(article),
    body: parseBody(article),
    body_format: 'plain_text',
    posted_at: parseTimestamp(article),
    reply_to: parseReplyTo(article),
    raw_extras: {
      url: article.querySelector('a.permalink')?.href,
    },
  };
});
```

The Rust-side adapter receives each returned object via the SDK's
`observe_dom` future stream and translates it to an AMPA
`inbound/message` notification with the appropriate `install_id`,
`delivery_id` (the platform's message ID), and routing metadata.

**Desktop pattern** — accessibility-event subscription:

```typescript
// On macOS for Messages.app
await ah.desktop.subscribe_events(
  {
    app: 'Messages',
    event_kinds: ['element_added', 'value_changed'],
    filter: { role: 'AXRow', parent_role: 'AXOutline' },
  },
  event => {
    if (event.kind !== 'element_added') return null;
    return {
      platform_message_id: event.element.identifier,
      author: event.element.find('AXStaticText.sender').value,
      body: event.element.find('AXStaticText.body').value,
      body_format: 'plain_text',
      posted_at: parseTimestamp(event.element),
    };
  },
);
```

**Polling fallback** — when no event API is available (e.g. some
mobile apps' desktop bridges), the adapter polls the accessibility
tree at a low frequency (every 5-15 seconds) and diffs against the
last observation. The SDK's `Polling::interval` helper handles the
diff bookkeeping.

### 5. Outbound translation

```rust
// Rust adapter handles outbound/send
async fn handle_outbound_send(&self, req: OutboundSend) -> Result<OutboundReceipt> {
    match req.target {
        OutboundTarget::Reply { thread_id, .. } => {
            // 1. Pace
            ah_automation_pacing::wait_for_natural_send_window(...).await?;

            // 2. Navigate to the thread (browser) or focus it (desktop)
            self.primitive.navigate_to_thread(&thread_id).await?;

            // 3. Open the reply composer
            self.primitive.click_with_motion("button.reply", MouseMotionOpts::preset_thoughtful()).await?;

            // 4. Type with cadence
            self.primitive.type_with_cadence(
                "textarea.composer",
                &req.body,
                TypingCadenceOpts::preset_thoughtful(),
            ).await?;

            // 5. Submit
            self.primitive.click_with_motion("button.submit", MouseMotionOpts::default()).await?;

            // 6. Observe confirmation (URL change, new toot on timeline)
            let new_id = self.primitive.wait_for_confirmation(Duration::from_secs(30)).await?;

            Ok(OutboundReceipt { platform_message_id: new_id, ... })
        }
        // ... other OutboundTarget variants
    }
}
```

### 6. Login-expired handoff

Mid-session, the adapter may observe its session is no longer
authenticated (a "Please log in" page, an accessibility node that
disappears, a 401 from a hidden XHR). It emits:

```rust
let response = self.primitive.request_human_attention(RequestHumanAttentionOpts {
    kind: AttentionKind::LoginExpired,
    title: format!("Re-login required: {}", self.platform_name),
    body: Some("Mastodon session expired. Open the screencast URL and re-authenticate.".into()),
    expect_response: true,
    urgency: Urgency::High,
    expires_in_secs: Some(3600),
}).await?;
```

This blocks the adapter until the operator completes the re-login (or
the timeout elapses). Outbound requests received during this period
are queued (per AMPA backpressure rules); inbound observation is
paused.

When the human responds via the configured sink, the primitive
resumes; the adapter validates "logged in" again and proceeds.

_Proposed ([AMPA § 10.7](Agent-Messaging-and-Presence-Adapters.md#107-handoff-urls-are-bearer-secrets-statusproposed),
`[status:proposed]`, until the operator approves it):_ a request with a view
is answered only in the signed-in inbox or in the view. An answer from a
sink, a 2FA code typed into a chat included, is refused, and the example
bodies' "Open the screencast URL" means taking over from the signed-in
inbox. Until the host can attest the adapter's view (AMPA § 10.7, HS10), a
login-expired request reaches the operator with a notice that take-over is
unavailable; the operator disables the install, signs its profile in as
for the bootstrap (§2), and enables the install again.

### 7. CAPTCHA / 2FA handoff

Same pattern as login-expired but typically transient and synchronous
(during an outbound action):

```rust
async fn handle_outbound_send(&self, req: OutboundSend) -> Result<OutboundReceipt> {
    // ... after submitting:
    match self.primitive.wait_for_confirmation_or_challenge(Duration::from_secs(30)).await? {
        OutboundResult::Confirmed { id } => Ok(OutboundReceipt { ... }),
        OutboundResult::Challenge(ChallengeKind::Captcha) => {
            let resp = self.primitive.request_human_attention(RequestHumanAttentionOpts {
                kind: AttentionKind::Captcha,
                title: "CAPTCHA on Mastodon outbound".into(),
                expect_response: true,
                urgency: Urgency::High,
                expires_in_secs: Some(300),
            }).await?;
            // Human solved CAPTCHA via the visual handoff URL; observe confirmation.
            let id = self.primitive.wait_for_confirmation(Duration::from_secs(30)).await?;
            Ok(OutboundReceipt { platform_message_id: id, ... })
        }
        OutboundResult::Challenge(ChallengeKind::TwoFactor) => {
            // Could include a response_schema if 2FA code is delivered via a side-channel.
            let resp: TwoFactorResponse = self.primitive.request_human_attention_typed(
                RequestHumanAttentionOpts {
                    kind: AttentionKind::TwoFactor,
                    title: "2FA code needed".into(),
                    expect_response: true,
                    response_schema: Some(serde_json::json!({
                        "type": "object",
                        "properties": { "code": { "type": "string" } },
                        "required": ["code"],
                    })),
                    urgency: Urgency::High,
                    expires_in_secs: Some(180),
                }
            ).await?;
            // Type the code into the form
            self.primitive.type_with_cadence("input.code", &resp.code, ...).await?;
            self.primitive.click_with_motion("button.submit", ...).await?;
            let id = self.primitive.wait_for_confirmation(Duration::from_secs(30)).await?;
            Ok(OutboundReceipt { platform_message_id: id, ... })
        }
    }
}
```

### 8. Reconnection and resumption

A primitive restart (Chromium crash, Electron renderer hang, OS
reboot) is handled by the primitive itself (respawn + cookie
persistence). The adapter sees a transient unavailability and resumes
on the next observation cycle. AMPA `state/save` and `state/load` are
used to persist a small JSON state (last-observed-message-id,
last-pacing-timestamp) across restarts.

## Rate-limit and pacing patterns

Volume restraint is the most reliable defense against detection. The
SDK enforces three caps independently:

1. **Per-outbound pacing**: every outbound goes through
   `ah_automation_pacing::wait_for_natural_send_window` before
   submitting. The window is the bot's configured "active hours"
   (see [Browser Automation § Idle pacing helper](Browser-Automation/README.md#human-like-interaction-primitives)).
2. **Per-second / per-minute rate-limits**: the AMPA host's
   `health/budget_update` notification informs the adapter of remaining
   quota; the adapter rejects further outbound with `rate_limited`
   error when at cap. Higher-level rate quotas (per-day, per-target)
   are enforced upstream by the
   [Delegated Agent Layer](Delegated-Agent-Layer.md).
3. **Inter-action think time**: between primitive actions (click →
   wait for response → next click), insert randomized delays
   sampled from the cadence preset. The SDK's
   `BrowserSession::sequence` and `DesktopSession::sequence`
   helpers do this automatically when composing actions.

## Output filter integration

The adapter does NOT need to implement output filters; they are
enforced upstream by the host before `outbound/send` reaches the
adapter. The adapter MAY add platform-specific filters (e.g. reject
posts longer than 500 chars on Mastodon) and report them as
`outbound/send` failures with the standard `policy_violation` error.

## Error handling

| Error category                | Adapter response                                                                                                                               |
| ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| Network transient             | Retry with exponential backoff (3 attempts max).                                                                                               |
| Primitive transient           | Restart primitive; log; emit `health/alert`.                                                                                                   |
| Authentication lost           | Emit `inbound/human_attention { kind: login_expired }`; pause outbound.                                                                        |
| CAPTCHA on outbound           | Emit `inbound/human_attention { kind: captcha }` synchronously.                                                                                |
| 2FA on outbound               | Emit `inbound/human_attention { kind: two_factor, response_schema }`; type the returned code.                                                  |
| Account flagged / restricted  | Emit `inbound/human_attention { kind: account_flagged }`; emit `inbound/auth_event` for downstream tooling; pause entirely until human action. |
| ToS prompt mid-session        | Emit `inbound/human_attention { kind: tos_prompt }`; pause until human accepts.                                                                |
| UI drift (selector not found) | Retry once with stale-selector cleanup; if persists, emit `inbound/human_attention { kind: attention, title: "UI changed" }`.                  |
| Permanent failure             | Return `outbound/send` error; do not retry beyond policy.                                                                                      |

## Worked example: Mastodon UI-automation adapter

Full adapter pseudocode, browser-backed. ~600 lines of Rust + JS in
practice; outline below.

### Manifest

```json
{
  "schema_version": "ampa-manifest/v1.1",
  "name": "ah-adapter-mastodon-ui",
  "channel_type": "mastodon",
  "version": "0.1.0",
  "protocol_versions": [1, 1.1],
  "binary": "/usr/local/lib/ah-adapters/mastodon-ui/ah-adapter-mastodon-ui",
  "args": ["serve", "--stdio"],
  "transport": { "kind": "stdio_json_rpc", "framing": "newline_delimited" },
  "capabilities": {
    "conversation_unit": "sliding_window",
    "body_format": "markdown",
    "mention_resolution": { "kind": "string_match", "bot_handle": "@bot" },
    "auth_model": { "kind": "credentials" },
    "webhook_signature_scheme": { "kind": "none" },
    "recommended_inbound_transport": "gateway_ws",
    "attention_capability": "full_read_act_on_mention",
    "supports_threading": "flat_replies",
    "supports_attachments": true,
    "adapter_class": "ui_automation",
    "required_executor_features": [
      {
        "name": "browser.automation",
        "version_req": ">=1.0",
        "attribute_constraints": [{ "kind": "Contains", "key": "engines", "value": "chromium" }]
      }
    ],
    "requires_browser_profile": true,
    "requires_desktop_session": false,
    "requires_human_bootstrap": true,
    "may_request_human_attention": true,
    "session_persistence": "cookies_in_profile",
    "expected_volume": "low_marketing",
    "terms_of_service_url": "https://docs.joinmastodon.org/user/acceptable-use/"
  },
  "install_form_schema": {
    "fields": [
      { "name": "instance_url", "label": "Mastodon Instance", "type": "string", "required": true },
      {
        "name": "bot_handle",
        "label": "Bot Account Handle (@user)",
        "type": "string",
        "required": true
      },
      {
        "name": "agent_browser_profile_id",
        "label": "Agent Browser Profile",
        "type": "agent_browser_profile_ref",
        "required": true
      }
    ]
  },
  "security": { "sandbox": "vm_required", "network_access": "outbound_only" },
  "process_lifecycle": {
    "per_install_session": true,
    "max_concurrent_sessions": 1,
    "respawn_policy": "on_crash"
  }
}
```

### Inbound observers

```typescript
// JS script evaluated in the browser session
const HOME_FEED = 'div[role="feed"][aria-label="Home"]';
const NOTIFICATIONS_FEED = 'div[role="feed"][aria-label="Notifications"]';

await ah.observeDom(HOME_FEED, mutation => {
  if (mutation.kind !== 'added' || mutation.node.tagName !== 'ARTICLE') return null;
  const a = mutation.node;
  const messageId = a.dataset.id;
  if (!messageId || seenMessages.has(messageId)) return null;
  seenMessages.add(messageId);
  return {
    platform_message_id: messageId,
    author: {
      handle: a.querySelector('a.account-handle').textContent,
      display_name: a.querySelector('span.display-name').textContent,
    },
    body: a.querySelector('div.content').textContent,
    body_format: 'plain_text',
    posted_at: a.querySelector('time').dateTime,
    reply_to: a.dataset.replyTo || null,
    raw_extras: { url: a.querySelector('a.permalink').href },
  };
});

await ah.observeDom(NOTIFICATIONS_FEED, mutation => {
  // Similar but distinguishes mention vs boost vs follow.
  // ...
});
```

The Rust side wraps each observation in `inbound/message` (for posts)
or `inbound/thread_event` (for notifications about thread activity)
and emits to the host.

### Outbound send

```rust
async fn handle_outbound_send(&self, req: OutboundSend) -> Result<OutboundReceipt> {
    // 1. Wait for natural send window
    ah_automation_pacing::wait_for_natural_send_window(...).await?;

    match req.target {
        OutboundTarget::Reply { thread_id, .. } => {
            self.primitive.navigate(&format!("{}/web/statuses/{}", self.instance_url, thread_id)).await?;
            self.primitive.click_with_motion("button.reply", MouseMotionOpts::preset_thoughtful()).await?;
            self.primitive.type_with_cadence("textarea.compose-form__textarea",
                &req.body, TypingCadenceOpts::preset_thoughtful()).await?;
            self.primitive.click_with_motion("button.compose-form__submit", MouseMotionOpts::default()).await?;
            let new_id = self.wait_for_new_status(Duration::from_secs(30)).await?;
            Ok(OutboundReceipt { platform_message_id: new_id, sent_at: Utc::now(), ..Default::default() })
        }
        OutboundTarget::Post { .. } => { /* similar */ }
        OutboundTarget::Boost { thread_id } => {
            self.primitive.click_with_motion(&format!("article[data-id='{}'] button.boost", thread_id), MouseMotionOpts::default()).await?;
            Ok(OutboundReceipt { platform_message_id: thread_id, ..Default::default() })
        }
    }
}
```

### Login-expired handler

```rust
async fn on_login_expired(&self) -> Result<()> {
    let resp = self.primitive.request_human_attention(RequestHumanAttentionOpts {
        kind: AttentionKind::LoginExpired,
        title: format!("Mastodon ({}): re-login", self.instance_url),
        body: Some("Session expired. Open the screencast URL and re-authenticate.".into()),
        expect_response: true,
        urgency: Urgency::High,
        expires_in_secs: Some(3600),
    }).await?;
    // Resume after operator action; sanity-check we're logged in.
    self.verify_logged_in().await?;
    Ok(())
}
```

## Worked example: iMessage UI-automation adapter (macOS desktop)

Desktop-backed. ~800 lines in practice due to accessibility-tree
fragility on macOS Messages.app.

### Manifest

Differs from Mastodon in:

```json
{
  "name": "ah-adapter-imessage-ui",
  "channel_type": "imessage",
  "capabilities": {
    "adapter_class": "ui_automation",
    "required_executor_features": [
      {
        "name": "desktop.automation",
        "version_req": ">=1.0",
        "attribute_constraints": [{ "kind": "Equals", "key": "os", "value": "macos" }]
      },
      {
        "name": "messaging.imessage",
        "version_req": ">=1.0",
        "scope_required": "PerSessionAccount"
      }
    ],
    "requires_browser_profile": false,
    "requires_desktop_session": true,
    "session_persistence": "passwordstore_with_unlock",
    "expected_volume": "low_marketing",
    "terms_of_service_url": "https://www.apple.com/legal/internet-services/icloud/en/terms.html"
  },
  "install_form_schema": {
    "fields": [
      { "name": "apple_id", "label": "Bot Apple ID", "type": "string", "required": true },
      {
        "name": "desktop_session_id",
        "label": "Bound Desktop Session",
        "type": "desktop_session_ref",
        "required": true
      }
    ]
  }
}
```

### Inbound observer

```typescript
// Subscribe to accessibility events on Messages.app
const Messages = ah.desktop.app('Messages');

await Messages.subscribe(
  {
    // Conversation list: AXOutline → AXRow per conversation.
    // Active conversation: AXScrollArea → AXGroup → AXStaticText (message bubbles).
    event_kinds: ['element_added', 'attribute_value_changed'],
  },
  event => {
    if (
      event.element.role === 'AXStaticText' &&
      event.element.parent.role === 'AXGroup' &&
      event.element.parent.identifier.startsWith('Message:')
    ) {
      const message = event.element.parent;
      const sender = message.find({ role: 'AXStaticText', identifier: 'sender' }).value;
      const body = message.find({ role: 'AXStaticText', identifier: 'body' }).value;
      const timestamp = message.find({ role: 'AXStaticText', identifier: 'timestamp' }).value;
      return {
        platform_message_id: message.identifier,
        author: { handle: sender },
        body,
        posted_at: parseTimestamp(timestamp),
      };
    }
    return null;
  },
);
```

### Outbound send

```rust
async fn handle_outbound_send(&self, req: OutboundSend) -> Result<OutboundReceipt> {
    ah_automation_pacing::wait_for_natural_send_window(...).await?;

    // 1. Focus Messages.app
    self.primitive.do_action("Messages", "raise", None).await?;

    // 2. Select the conversation (AXOutline row matching the target)
    let row_path = self.find_conversation_row(&req.target).await?;
    self.primitive.do_action(&row_path, "select", None).await?;

    // 3. Click into the compose field
    let compose_path = self.primitive.find_elements(ElementQuery {
        role: Some("AXTextArea"), name: Some("iMessage"), ..Default::default()
    }).await?.first().expect("compose field").path.clone();
    self.primitive.click_with_motion_to_element(&compose_path, MouseMotionOpts::preset_thoughtful()).await?;

    // 4. Type with cadence
    self.primitive.type_with_cadence(&req.body, TypingCadenceOpts::preset_texting()).await?;

    // 5. Press return
    self.primitive.do_action(&compose_path, "press_key", Some("return")).await?;

    // 6. Wait for the message to appear in the conversation
    let id = self.wait_for_sent_confirmation(Duration::from_secs(15)).await?;
    Ok(OutboundReceipt { platform_message_id: id, ..Default::default() })
}
```

### Login-expired handler

```rust
async fn on_apple_id_signed_out(&self) -> Result<()> {
    let resp = self.primitive.request_human_attention(RequestHumanAttentionOpts {
        kind: AttentionKind::LoginExpired,
        title: format!("Messages.app signed out ({})", self.apple_id),
        body: Some("Apple ID session lapsed. Open the RustDesk URL and sign back in via Messages > Preferences.".into()),
        expect_response: true,
        urgency: Urgency::High,
        expires_in_secs: Some(7200),
    }).await?;
    self.verify_apple_id_signed_in().await?;
    Ok(())
}
```

## Testing patterns

### Unit-test the adapter's inbound translator

Mock DOM mutations / accessibility events; verify the translator emits
the expected AMPA `inbound/message` payload. Fast, runs in CI without
a real browser or desktop.

### Integration-test against a local platform instance

For Mastodon, Bluesky, Zulip, IRC: spin up a Docker container of the
real platform via a test fixture (matches the
[email channel's Mailpit pattern](../milestones/Email-Channel.milestones.org)).
Drive end-to-end:

1. Start fixture container.
2. Start adapter with a test browser profile bound to a test account.
3. Post a message on the platform from a "second account" (test
   client uses the API directly to inject).
4. Assert AMPA `inbound/message` arrives at the test host.
5. Issue `outbound/send` via AMPA; assert the message appears on the
   platform.

For platforms with no easy self-hostable instance (Twitter/X,
LinkedIn, iMessage), the integration test runs against a **mock UI**:
a static HTML page (for browser) or a small AppleScript-driven fake
Messages app (for iMessage). The mock UI is sufficient to verify the
adapter's translation logic; real-platform smoke tests are run
manually before release (the cutover runbook documents them).

### End-to-end test with a delegated agent

The full vertical-slice integration test:

1. Provision a Delegated Agent bound to the adapter install, in
   `DraftForApproval` mode.
2. Inject a mention on the platform from a second account.
3. Adapter emits `inbound/message`; host routes to the delegated
   agent.
4. Delegated agent reads its workspace docs, produces a draft.
5. Output filters apply; passes.
6. Draft Notification fires.
7. Test harness approves via REST.
8. Adapter receives `outbound/send`; the message appears on the
   platform.
9. Audit log verified end-to-end.

This is the test that proves the adapter, the Delegated Agent layer,
Notification Routing, and the primitive all compose correctly. It is
expensive but high-signal; one per adapter family.

### Login-handoff test

1. Start adapter with cookies cleared in the profile.
2. Adapter emits `inbound/human_attention { kind: login_expired,
visual_handoff_url }`.
3. Test harness opens the URL (via Playwright on the CDP screencast
   in a separate browser context, or via RustDesk web client headless
   driver for desktop).
4. Test harness types credentials, completes 2FA via a test account
   that uses a known TOTP secret.
5. Adapter observes "logged in"; resumes.

This test proves the human-handoff path works without requiring a
real human in CI.

_Proposed ([AMPA § 10.7](Agent-Messaging-and-Presence-Adapters.md#107-handoff-urls-are-bearer-secrets-statusproposed),
`[status:proposed]`, until the operator approves it):_ in step 3 the
harness takes over as the addressed person does: it mints a handoff link
with that person's test credential and redeems it once. On the way it
checks acceptance criteria HS-AC1 to HS-AC4: no sink message and no log
line holds a usable URL, a second redemption of the link is refused, and so
is a fresh link redeemed with another credential. Until the host can attest
the adapter's view (AMPA § 10.7, HS10), no link can be minted, so steps 3
and 4 cannot run: the harness checks HS-AC11 instead (the request arrives
with the take-over-unavailable notice, and the dropped URL is audited by
its digest).

## Conformance checklist

An adapter is conformant when:

- [ ] Declares `adapter_class: ui_automation` in the manifest.
- [ ] Declares `required_executor_features` including
      `browser.automation` or `desktop.automation`.
- [ ] Declares `requires_human_bootstrap`,
      `may_request_human_attention`, and `terms_of_service_url`.
- [ ] Implements the bootstrap action (login-flow handoff).
- [ ] Uses `ah-ampa-ui-adapter-sdk` (no roll-your-own AMPA stream
      handling).
- [ ] Uses the SDK's `type_with_cadence` and `click_with_motion`
      for all typing and clicking (no raw `type` / `click` without
      cadence options).
- [ ] Emits `inbound/human_attention` for login-expired, CAPTCHA,
      2FA, ToS prompts, and account flags.
- [ ] _Proposed (AMPA § 10.7):_ never logs or persists its view URL,
      and sends it nowhere but in `visual_handoff_url` (not in a title,
      a body or `extras`).
- [ ] Respects `health/budget_update` and rejects outbound when
      over budget.
- [ ] Persists state via AMPA `state/save` so a restart resumes
      without re-processing already-observed events.
- [ ] Has a unit-test suite covering the inbound translator.
- [ ] Has an integration test against a local-fixture platform or a
      mock UI.
- [ ] Has a documented manual smoke test for the cutover runbook.
- [ ] Ships a cutover runbook at
      `docs/operations/<platform>-cutover.md`.

## Cross-references

- [Agent Messaging and Presence Adapters](Agent-Messaging-and-Presence-Adapters.md) —
  AMPA v1.1 protocol; the contract this document implements.
- [Browser Automation](Browser-Automation/README.md) — the
  primitive web-based adapters bind to.
- [Computer Use](Computer-Use/Computer-Use.md) — the primitive
  desktop-based adapters bind to.
- [Agent Browser Profiles](Agent-Browsers/Agent-Browser-Profiles.md) —
  v2 schema fields (`authenticatedOrigins`, `platformBindings`,
  `fingerprint`).
- [Notification Routing](Notification-Routing.md) — where
  `inbound/human_attention` notifications surface.
- [Executor Enrollment § 6.8](Executor-Enrollment.md#68-capability-advertisement) —
  capability matching at session placement time.
- [Delegated Agent Layer](Delegated-Agent-Layer.md) — the typical
  configurer + consumer of UI-automation adapters.
- [Communication Channels](Communication-Channels.md) — the
  underlying channel trait.
