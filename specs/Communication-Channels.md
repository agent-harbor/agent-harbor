---
title: Communication Channels
status: Draft
last_updated: 2026-12-11
---

# Communication Channels

## Summary

Communication Channels provides a unified abstraction for all interactions between Agent Harbor and its users. Rather than hard-coding communication into specific UIs, the system defines a `CommunicationChannel` trait that decouples message routing from delivery. This enables the [Manager Agent](Manager-Agent.md) to send notifications, request feedback, and deliver reports through whichever channel the user prefers — CLI, WebUI, Slack, email, or [voice](Voice-Channel.md).

> **See also:** [Notification Routing](Notification-Routing.md) extends
> this trait with a persistent inbox, typed response/ack state machine,
> DB-backed and REST-managed configuration, presence-aware sink
> resolution, per-delegated-agent override scopes, and a pluggable
> `Sink` registry that lets non-channel delivery targets (WebUI inbox,
> webhook, MQTT, push, SMS) participate alongside `CommunicationChannel`
> implementations. The `ChannelRouter` described in this document is the
> in-memory, TOML-configured routing engine that ships as the bootstrap
> default; when a tenant's Notification Routing DB tables hold rules,
> those rules take precedence and the TOML defaults are loaded into the
> registry only when DB rules are absent for the user.

## Goals

- Define a single abstract interface for all communication between agents and users.
- Support channel-specific capabilities (rich content, real-time interaction, attachments) without leaking them into the core abstraction.
- Enable user-configurable routing: different message types go to different channels based on urgency and user preference.
- Integrate cleanly with the existing Human Feedback mechanism from [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md).
- Ask the user where they are: a feedback request returns on the channel its task arrived on, and the channel's capabilities are modelled well enough to decide what can be asked there ([Channel Symmetry](#channel-symmetry)).
- Allow new channels to be added without modifying existing code.

## Non-Goals

- Agent-to-agent communication (that uses ACP and the REST API directly).
- Replacing the existing TUI or WebUI implementations. Those continue to work as they do today; this spec wraps them as channel implementations.
- Real-time streaming of agent stdout/stderr. That remains a session-level concern handled by the existing event system.

## Architecture

```
┌─────────────────────────────────────────────────────────────────┐
│  Manager Agent / Loop Driver                                     │
│                                                                   │
│  channel_router.send(message, urgency, preferences)              │
└────────────────────────┬────────────────────────────────────────┘
                         │
                ┌────────▼─────────┐
                │  Channel Router   │
                │  (routes by       │
                │   urgency +       │
                │   preference)     │
                └────────┬─────────┘
                         │
         ┌───────────────┼───────────────┬──────────────┐
         │               │               │              │
    ┌────▼────┐   ┌──────▼──────┐  ┌─────▼─────┐  ┌────▼────┐
    │  CLI    │   │   WebUI     │  │   Slack   │  │  Voice  │
    │ Channel │   │   Channel   │  │  Channel  │  │ Channel │
    └─────────┘   └─────────────┘  └───────────┘  └─────────┘
```

## Abstract `CommunicationChannel` Trait

```typescript
interface ChannelCapabilities {
  supports_rich_content: boolean; // HTML, markdown rendering
  supports_attachments: boolean; // files, images
  supports_realtime: boolean; // bidirectional, low-latency
  supports_threading: boolean; // message threads/replies
  supports_annotation: boolean; // user can draw on an attachment / anchor comments
  supports_interactive_html: boolean; // hosts agent-authored HTML (sandboxed iframe)
  supports_variant_comparison: boolean; // several candidates side by side, annotated independently
  supports_inline_reply: boolean; // user can answer a feedback request where it appears
  max_message_length?: number; // character limit (null = unlimited)
  content_formats: ContentFormat[]; // "text" | "markdown" | "html"
}

interface Message {
  id: string;
  content: string;
  format: ContentFormat;
  urgency: 'low' | 'medium' | 'high' | 'critical';
  category: MessageCategory;
  task_id?: string;
  thread_id?: string;
  attachments?: Attachment[];
  metadata?: Record<string, string>;
}

type MessageCategory =
  | 'task_completion' // task finished successfully
  | 'task_failure' // task failed
  | 'feedback_request' // agent needs user input
  | 'progress_update' // periodic status
  | 'error_escalation' // something needs attention
  | 'heartbeat_report' // proactive check-in result
  | 'general'; // other

interface CommunicationChannel {
  /** Unique identifier for this channel type. */
  channel_id(): string;

  /** What this channel can do. */
  capabilities(): ChannelCapabilities;

  /** Send a message through this channel. */
  send(message: Message): Promise<SendResult>;

  /** Receive messages (for channels that support user-initiated input). */
  receive(options?: { timeout_ms?: number }): Promise<Message | null>;

  /** Subscribe to incoming messages (for real-time channels). */
  subscribe(callback: (message: Message) => void): Unsubscribe;

  /** Check if the channel is currently available/connected. */
  is_available(): Promise<boolean>;
}

type SendResult = { success: true; delivery_id: string } | { success: false; error: string };
type Unsubscribe = () => void;
```

Every capability defaults to `false`: a channel that does not state a capability does not have it. In particular `supports_annotation` is never inferred from `supports_rich_content` — Slack, email and Telegram render rich content and none of them lets a user draw on a design — because whether an annotated request is deliverable on a channel is exactly what the field decides. The Rust model is `ChannelCapabilities` in `crates/ah-core/src/communication.rs` (fields `rich_content`, `file_attachments`, `real_time`, `threading`, `annotation`, `interactive_html`, `variant_comparison`, `inline_reply`); the shared wire vocabulary for a single capability is `ChannelCapability` in `crates/ah-rest-api-contract/src/channels.rs`.

A channel that can delete what it posted reports the platform's message id when it sends (`send_tracked`) and implements `retract`; one that cannot (an incoming webhook) reports `Unsupported`, and the caller posts a withdrawal notice instead (see [Withdrawal retracts the delivery](#withdrawal-retracts-the-delivery)).

## Built-in Channels

The built-in channels are Agent Harbor's own surfaces: CLI, WebUI, REST API, the launcher and the tray. Their capabilities are declared once, in `builtin_channel_capabilities` (`crates/ah-core/src/communication.rs`), and the channel types (`CliChannel`, `WebUiChannel`, `RestApiChannel`, `LauncherChannel`, `TrayChannel`) report exactly those. Summary of the feedback-relevant capabilities:

| Channel  | Rich content | Attachments | Annotation | Interactive HTML | Variant comparison | Inline reply |
| -------- | ------------ | ----------- | ---------- | ---------------- | ------------------ | ------------ |
| CLI      | Yes          | No          | No         | No               | No                 | Yes          |
| WebUI    | Yes          | Yes         | Yes        | Yes              | Yes                | Yes          |
| REST API | Yes          | Yes         | Yes        | Yes              | Yes                | Yes          |
| Launcher | Yes          | Yes         | Yes        | Yes              | Yes                | Yes          |
| Tray     | No           | No          | No         | No               | No                 | No           |

The built-in surfaces read their feedback deliveries from the server's per-channel feed, `GET /api/v1/feedback-deliveries?channel=<id>` ([REST-Service/API.md §Feedback](REST-Service/API.md#feedback)).

### CLI Channel

The existing terminal/TUI interface, wrapped as a `CommunicationChannel`.

| Capability   | Value                                       |
| ------------ | ------------------------------------------- |
| Rich content | Markdown (rendered via terminal formatting) |
| Attachments  | No (file paths only)                        |
| Real-time    | Yes (interactive TUI session)               |
| Threading    | No                                          |
| Annotation   | No                                          |
| Inline reply | Yes (interactive prompts)                   |

**Behavior**: Messages appear in the TUI activity feed. Feedback requests create interactive prompts. When no TUI session is active, messages queue until the next `ah` CLI invocation.

### WebUI Channel

The existing web interface, wrapped as a `CommunicationChannel`.

| Capability         | Value                                                |
| ------------------ | ---------------------------------------------------- |
| Rich content       | HTML, Markdown                                       |
| Attachments        | Yes (inline images, file downloads)                  |
| Real-time          | Yes (WebSocket)                                      |
| Threading          | Task-scoped activity, not message threads            |
| Annotation         | Yes (drawing surface over images and rendered HTML)  |
| Interactive HTML   | Yes (`custom_form` and `url` attachments in iframes) |
| Variant comparison | Yes (each candidate annotated independently)         |
| Inline reply       | Yes                                                  |

**Behavior**: Messages appear in the WebUI notification panel and task activity feed. Supports rich formatting, inline diffs, and interactive feedback forms. Tasks started from the WebUI declare `origin: { "channel": "webui" }`.

### REST API Channel

For programmatic integrations and custom UIs.

| Capability   | Value                                                      |
| ------------ | ---------------------------------------------------------- |
| Rich content | JSON-structured                                            |
| Attachments  | Yes (URLs)                                                 |
| Real-time    | Via webhooks or polling                                    |
| Threading    | Yes (via thread_id)                                        |
| Feedback     | The structured request itself, content links and `respond` |

**Behavior**: Messages are delivered via webhook POST or queued for polling. Enables custom dashboards, mobile apps, and third-party integrations. A feedback request reaches a REST client as the structured request, so nothing it needs is lost on the way; the REST API channel therefore declares every feedback capability. A task created over REST without an `origin` arrived on this channel and is recorded as `rest_api`.

### Launcher Channel

The keyboard-shortcut prompt box ([Slint-Tier1-Launcher-PRD.md](Slint-Tier1-Launcher-PRD.md)), expected to be how most users start work.

| Capability         | Value |
| ------------------ | ----- |
| Rich content       | Yes   |
| Attachments        | Yes   |
| Real-time          | Yes   |
| Threading          | No    |
| Annotation         | Yes   |
| Interactive HTML   | Yes   |
| Variant comparison | Yes   |
| Inline reply       | Yes   |

**Behavior**: A task the launcher submits declares `origin: { "channel": "launcher" }`. The launcher is a local, interactive, graphical channel, and a request returning to it is served by the Agent Harbor app's feedback surface — the same renderer as the WebUI — with interactive HTML, annotation and variant comparison. The expected common case is also the most capable one, and the model exploits that rather than averaging it away. The Agent Harbor app reads the launcher's deliveries from `GET /api/v1/feedback-deliveries?channel=launcher` (`electron-app/src/main/tray-feedback-feed.ts`, the same poller as the tray) and raises a notification for each new request that opens it in the app window.

### Tray Channel

The Agent Harbor tray icon, owned by the resident Tier-1 launcher (`crates/ah-background/src/tray.rs`, [Auto-Daemonization.md](Auto-Daemonization.md) §_Tier 1_).

| Capability   | Value                                 |
| ------------ | ------------------------------------- |
| Rich content | No (a native menu line)               |
| Attachments  | No                                    |
| Real-time    | Yes (the feed is polled continuously) |
| Threading    | No                                    |
| Annotation   | No                                    |
| Inline reply | No (a menu cannot take an answer)     |

**Behavior**: The tray can show a short label and open a link, nothing more, so every feedback request delivered to it is an **announcement**: the question, what it needs that the tray cannot show, and a link that opens the Agent Harbor app at the request. New announcements also raise an OS notification that opens the request in the app; a withdrawn request leaves the menu. The tray reads `GET /api/v1/feedback-deliveries?channel=tray` from the running daemon (`crates/ah-background/src/activity_feed.rs`; rendering in `tray_feedback.rs`). A link of the form `<origin>/tasks/<task>?feedback=<id>` opens as the deep link `agent-harbor://task/<task>?feedback=<id>` when the app is installed to handle the scheme ([Handling-AH-URL-Scheme.md](Handling-AH-URL-Scheme.md)), and on the WebUI page in the browser otherwise. It refuses to show a delivery without an http(s) link, and shows even a delivery recorded as served in full as an announcement, because the tray cannot take an answer in place. A request about a mockup derived from the user's own product is listed on the feed with its disclaimer (`derived`, [Agent-Feedback.md §Derived mockups](Agent-Feedback.md#derived-mockups)); the tray marks the row `[Mockup]`, shows both halves of the disclaimer on the rows beneath it and in the notification, and refuses a feed whose marker arrived without its disclaimer.

## Future Channels

### Slack Channel

```typescript
class SlackChannel implements CommunicationChannel {
  // Posts to a configured Slack channel or DM
  // Supports threading, rich blocks, and file attachments
  // Feedback requests become interactive Slack messages with buttons
}
```

### Email Channel

```typescript
class EmailChannel implements CommunicationChannel {
  // Sends email notifications for non-urgent, long-form content
  // Feedback requests include reply-by-email support
  // Best for: daily digests, completion reports, error escalations
}
```

#### Inbound email: agent mailboxes

Agents receive email at **mailboxes Agent Harbor owns**: replies to feedback
requests, mail that starts sessions ([Inbound-Agent-Policies.md](Inbound-Agent-Policies.md)),
login links and verification codes forwarded by the user
([Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md)), and provider
confirmation mail during credential setup
([Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md) CM4/CM5).

**Address model.** One dedicated mail domain per deployment, flat local parts:

```
{user-slug}.{purpose}@{mail-domain}
```

- Hosted platform: `{mail-domain}` is `mail.agent-harbor.com`, e.g.
  `alice.manager@mail.agent-harbor.com`.
- Self-hosted (OSS): an address template in configuration, e.g.
  `"{slug}.{purpose}@ah.example.com"`; a single-user deployment may drop the
  slug (`"{purpose}@ah.example.com"`) or use plus-addressing on an existing
  mailbox (`"agents+{slug}.{purpose}@example.com"`; slug-less
  `"agents+{purpose}@example.com"` combines both).
- Configuration: exactly one of `inbound-email.mail-domain` (hosted shape) or
  `inbound-email.address-template` (self-hosted); setting both is an error and
  setting neither means the deployment has no inbound mailboxes — there is no
  built-in default domain. The template grammar is
  `[<mailbox>+]["{slug}."]"{purpose}"@<domain>`: `{purpose}` is required and ends
  the local part, `{slug}` is optional and followed directly by `.`, the only
  literal text is a plus-addressing mailbox prefix, and the domain carries no
  placeholders. See [Configuration.md §`[inbound-email]` Section](Configuration.md#inbound-email-section).
- Slugs and purpose names are `[a-z0-9-]`; `.` separates slug and purpose, so the
  local part always parses unambiguously (under a slug-less template a `.` in the
  local part is simply invalid); comparison is case-insensitive (addresses are
  normalised to lowercase); the local part stays within 64 octets
  ([RFC 5321 §4.5.3.1.1](https://www.rfc-editor.org/rfc/rfc5321#section-4.5.3.1.1)) —
  an address that would exceed it is refused when minted, not truncated.
- Per-user subdomains (`{purpose}@{slug}.{mail-domain}`) are deliberately not
  used: for receive-only mailboxes they are cosmetic, and mail providers cap or
  forbid per-subdomain/wildcard routing.

**Guessable and secret purposes.** Purposes like `manager` are guessable and
are acceptable only where the handler also authenticates the sender (sender
allowlist, DKIM/DMARC). Purposes that carry credentials embed a high-entropy,
rotatable token — `alice.login-<token>@mail.agent-harbor.com` — and are
handled by the single-use correlation engine (`email_link`). The token is 128
bits from a cryptographically secure random generator, encoded as lowercase
base32hex without padding
([RFC 4648 §7](https://www.rfc-editor.org/rfc/rfc4648#section-7)) — 26
characters of `[0-9a-v]`, inside the purpose charset — which leaves 31 octets
for the slug under the default template. The `login` purpose name is reserved:
`login` without a valid token is refused rather than treated as a guessable
purpose. Implementation: `ah_credentials::inbound_address` (format, template,
parser) and `email_link::InboundAddress` (mint and rotate).

**The routing key is the envelope recipient**, not the `To:` header: mail a
user forwards with a mail-provider filter keeps the user's own address in
`To:`. Every inbound backend must deliver the envelope recipient.

**The inbound message API (provider-neutral).** Every external mail provider
reaches Agent Harbor through one endpoint; provider specifics live in small
adapters outside the product core.

```
POST /api/v1/inbound-email/messages
Content-Type: message/rfc822            # the raw message, byte-for-byte
X-AH-Envelope-To: alice.login-<token>@mail.agent-harbor.com   # repeatable
X-AH-Envelope-From: forwarder@example.com                     # MAIL FROM, may be empty
X-AH-Received-At: 2026-10-15T12:00:00Z
X-AH-Signature: keyid=<id>, ts=<unix>, nonce=<random>, sig=<hex>
```

- The body is the unmodified RFC 5322 message, so Agent Harbor verifies DKIM
  itself and no provider parsing leaks into the core.
- The envelope recipients are the routing key; the envelope sender is
  informational (forwarders rewrite it).
- **Signature:** HMAC-SHA256 under the adapter's key (`keyid`) over the
  method, path, timestamp, nonce, the envelope headers and the SHA-256 of the
  body. The server rejects unknown or revoked keys, timestamps outside a short
  window and replayed nonces. Each adapter has its own key, stored only in that
  adapter's secret store and the server's runtime secrets, never in
  infrastructure state.
- Responses: `202` accepted, once dispatch has settled every recipient (step 6
  below); `400` malformed; `401` signature
  failure; `413` over the size limit; `5xx` retryable (adapters retry with
  backoff; the nonce makes retries safe to deduplicate). A `429` from the
  server's front-door rate limiting is retryable like a `5xx`.
- **Rate limits.** A request whose `X-AH-Signature` names a configured,
  unrevoked key with a timestamp inside the window (the checks of step 2
  below, made before the body is read) is counted per adapter key against
  `inbound-email.adapter-requests-per-minute` (default 3000): an adapter such
  as an Email Worker or a Lambda function sends its requests from egress
  addresses shared with other tenants of its platform, so a per-IP limit would
  refuse legitimate bursts. Every other
  request to the route, and every relay webhook request, is counted per client
  IP (`X-Forwarded-For`) against the server's general limit (default 60 a
  minute) — not under the synthetic default tenant the tenant middleware gives
  tenant-exempt routes, which would pool all unauthenticated callers. The HMAC
  covers the body and is checked later, so a party that knows a key id (key
  ids are not secret) can spend that key's allowance with requests that are
  then refused `401`; it cannot get a message accepted, and the adapter
  retries the `429`. Implementation: `middleware::rate_limit`
  (`RateLimitState::bucket_for`), `InboundEmailApi::rate_limit_key_id`.
- **Failed signatures (☐ planned).** The key's allowance is charged only after
  the signature has verified, and before the nonce is claimed. Requests whose
  signature doesn't verify are counted for each pair of key id and client
  address (for IPv6, its /64 prefix) against
  `inbound-email.bad-signatures-per-minute` (default 60). A pair past that limit
  is refused with a retryable `429` before the body is read, and the nonce stays
  unclaimed. This count doesn't affect requests with the same key from other
  addresses.
  - The table of pairs is bounded, and its entries expire after a minute without
    a failure. When it is full, the entry that has been idle longest makes room.
  - The client address is found as for the web sign-in
    ([WebUI-PRD.md](WebUI-PRD.md)): behind a proxy listed in
    `webui.trusted-proxies` it is the address which that proxy added, otherwise
    the peer's own. `ah-rest-server --config` reads this key too. Behind an
    unlisted proxy all clients count as one address, so the server logs a warning,
    at most once a minute, when an unlisted peer sends a forwarded address.
  - At most `inbound-email.max-unverified-reads` bodies (default 32) are read at
    the same time before their signatures are checked, and together they hold at
    most `inbound-email.max-unverified-bytes` (☐ planned, default 256 MiB); a
    request that would pass it is answered `429` without its body being read. One
    client address holds at most a quarter of these places (at least one), and a
    body has to arrive within 30 seconds. A read
    that ends without a verified signature counts as a failure. A request past
    either limit on places is answered `429` without its body being read.
  - An adapter that shares its address with a sender of failing requests is
    refused with it and retries. Tests cover this case: another address with the
    same key is accepted, a refused request can be sent again with its nonce, and
    the delay is measured against the time for which a login waits for its mail.

  _Design choice, 2026-12-28._ The numbers and ranges, the /64 prefix, the expiry and
  eviction rules and the names of the keys are details added here.

Implementation: `ah_rest_server::inbound_email` (request verification, keys,
replay store, dispatch seam), `handlers::inbound_email` (the route),
`ah_bot_manager::adapters::email::authentication` (DKIM / DMARC). The rest of
this part is the precise contract an adapter implements.

**Request headers.** Header values are UTF-8 without control characters;
surrounding spaces and tabs are not part of a value.

| Header               | Occurrence                | Value                                                                                                                                                                                                                                                                                                                    |
| -------------------- | ------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `Content-Type`       | once                      | `message/rfc822` (parameters are ignored)                                                                                                                                                                                                                                                                                |
| `X-AH-Envelope-To`   | 1 to 50, one address each | one envelope recipient (RCPT TO) per field, in the order the provider reported them; a field holds a single `local@domain` of at most 254 octets, not a list. More recipients go in several requests, each with its own nonce (HTTP servers cap header counts; an Email Worker sees one recipient per invocation anyway) |
| `X-AH-Envelope-From` | at most once              | MAIL FROM; empty, `<>` or absent for the null reverse-path                                                                                                                                                                                                                                                               |
| `X-AH-Received-At`   | once                      | when the provider received the message, [RFC 3339](https://www.rfc-editor.org/rfc/rfc3339)                                                                                                                                                                                                                               |
| `X-AH-Signature`     | once                      | `keyid=<id>, ts=<unix>, nonce=<random>, sig=<hex>` — comma-separated, optional spaces, each parameter exactly once in any order, no other parameters                                                                                                                                                                     |

- `keyid`: 1-64 characters of `[A-Za-z0-9._-]`.
- `ts`: the signing time in Unix seconds, 1-12 decimal digits.
- `nonce`: 16-128 characters of `[A-Za-z0-9_-]`, chosen randomly (at least 96
  bits) **once per delivery** and kept for every retry of that delivery.
- `sig`: the HMAC-SHA256 ([RFC 2104](https://www.rfc-editor.org/rfc/rfc2104))
  of the canonical signing string under the adapter key, as 64 hex digits.

**Canonical signing string.** These fields joined by a single LF (`0x0A`), with
no trailing LF; header values as sent (trimmed of surrounding spaces and tabs):

```
AH-INBOUND-EMAIL-V1
<method>               uppercase: POST
<path>                 the request path as sent on the request line, without the query string
<ts>                   the ts= value
<nonce>                the nonce= value
<envelope-from>        the X-AH-Envelope-From value as sent, "<>" included (an empty line when absent)
<received-at>          the X-AH-Received-At value
<n>                    the number of X-AH-Envelope-To fields, in decimal
<envelope-to 1>        each X-AH-Envelope-To value, in the order sent
...
<envelope-to n>
<body-sha256>          lowercase hex SHA-256 of the request body
```

No field can contain a LF, so the string is unambiguous. The adapter key is the
UTF-8 bytes of the configured secret.

**Test vector.** Key `ah-inbound-email-test-vector-key-0001`; body (CRLF line
endings) `From: Alice <alice@example.com>\r\nTo: alice@example.com\r\nSubject: Test vector\r\n\r\nHello.\r\n`,
whose SHA-256 is
`379d259df14389ab11096caf74595f3f54c750a31e3395b5a88cb42a9cba2032`; `POST
/api/v1/inbound-email/messages`; `ts=1792065600`;
`nonce=6f0d3c1e9a8b4f27b5d1c0e2a3f49876`; envelope sender
`forwarder@example.com`; received at `2026-10-15T12:00:00Z`; recipients
`alice.login-0123456789abcdefghijklmnoo@mail.agent-harbor.com` then
`alice.manager@mail.agent-harbor.com`. The canonical string is

```
AH-INBOUND-EMAIL-V1
POST
/api/v1/inbound-email/messages
1792065600
6f0d3c1e9a8b4f27b5d1c0e2a3f49876
forwarder@example.com
2026-10-15T12:00:00Z
2
alice.login-0123456789abcdefghijklmnoo@mail.agent-harbor.com
alice.manager@mail.agent-harbor.com
379d259df14389ab11096caf74595f3f54c750a31e3395b5a88cb42a9cba2032
```

and the signature is
`sig=b06684f85e7f29c832f372c8160efbb0f6c2ecc8fc8331592c947cd8ebdc8bf1`. The
request digest (below) is
`e522e18c71e188b2848655963ecb4103ced9cee95fc07dab72289a85b8293bd5`.
`test_inbound_message_api_signing_string_vector`
(`crates/ah-rest-server/tests/inbound_email_api.rs`) asserts these values.

**Verification order.** Nothing about the message is examined before the
request is authenticated:

1. `Content-Type`, `X-AH-Signature` and the envelope headers are checked for
   form: `400` (a missing `X-AH-Signature` is `401`).
2. The key must be configured and not revoked, and `ts` within the window of
   the server clock (`inbound-email.signature-window-seconds`, default ±300 s):
   otherwise `401`. The body has not been read yet. ☐ Planned: a pair of key and
   address with too many failed signatures is answered `429` here.
3. The body is read up to `inbound-email.max-message-bytes` (default 25 MiB,
   Cloudflare Email Routing's maximum message size; the existing relay webhooks
   inherit the 2 MiB default of the HTTP framework): `413` beyond it, whether
   declared by `Content-Length` or discovered while a chunked body streams. An
   empty body is `400`. The HMAC is then compared in constant time: `401` on
   mismatch.
4. The nonce is claimed (retry semantics below). ☐ Planned: the key's allowance
   is charged just before, `429` when it is used up.
5. The body must parse as an RFC 5322 message with a header section (`400`);
   the sender is verified (below) and the recipients routed through the address
   model.
6. The message is handed to the dispatch seam, and `202 {"status":"accepted"}`
   is answered once dispatch has settled every recipient; until then the nonce
   claim is pending, so a retry after the claim is taken over is processed,
   not answered `duplicate`. An adapter's request timeout covers that dispatch
   time.

Every `401` has the same body (`{"error":"unauthorized"}`); the reason is
logged with the key id, never the secret. `400`, `413` and `503` bodies carry a
diagnostic. `503` carries `Retry-After`.

**Retries and replays.** The replay store holds one claim per `(keyid, nonce)`
with the **request digest** — the lowercase hex SHA-256 of the canonical
signing string without its `<ts>` line, which identifies a delivery regardless
of when it was signed:

- a fresh nonce is claimed and the request processed;
- the same nonce with the same digest, after the delivery was accepted, is
  answered `202 {"status":"duplicate"}` without reprocessing — an identical
  retry, a retry re-signed with a fresh `ts`, and a replay of captured bytes
  within the window all land here and have no effect;
- the same nonce with a different digest (other body, recipients, sender or
  receipt time) is a replayed nonce: `401`;
- the same nonce and digest while the first request is still being processed
  (its claim pending) is `503` (retry later);
- a request answered `5xx` releases its claim, so the retry is processed; one
  refused `400`/`401`/`413` before the claim never consumes the nonce. A claimed
  request is processed to completion even if the adapter disconnects, so its
  claim is always settled while its server runs. A pending claim carries its
  own token (the time it was written); one older than ten minutes (its process
  stopped before dispatch settled) is taken over by the next retry, which is
  processed, and completing or releasing a claim acts only while the row is
  still that claim's, as for the Email Channel handoff below. The dispatch of a
  claimed message is bounded below the takeover time, and an adapter's request
  timeout covers that bound.

A completed claim expires `signature-window-seconds` after the later of `ts`
and its arrival — past the last instant a request with that `ts` could pass
step 2 — and expired claims are pruned on later claims. A pending claim does
not expire: it is completed, released or taken over (above), so a retry
re-signed with a fresh `ts` while the first request is still dispatching is
answered `503`, never processed a second time. _Proposed 2026-12-26_: a
pending claim older than the takeover time is pruned with the expired claims,
since a retry would take it over anyway, so one whose retry never comes (the
adapter dropped its copy) does not stay. The store therefore stays bounded by
the request rate times the window or the takeover time, whichever is longer.
A retry after expiry needs a fresh `ts` and is processed again; dispatch of
credential-bearing purposes is single-use anyway. Claims live in the server
database (`inbound_email_nonces`), so replicas that share the hosted
PostgreSQL share replay protection, and a restart does not reopen the window.

**Adapter keys.** Runtime secrets, never configuration or infrastructure
state: `AH_INBOUND_EMAIL_KEYS` holds comma-separated `<keyid>=<secret>`
entries (secrets of 32-512 printable ASCII characters without spaces or commas,
e.g. `openssl rand -hex 32`); several entries let an adapter rotate without
downtime. `AH_INBOUND_EMAIL_REVOKED_KEY_IDS` lists key ids that are refused even
while still listed. On the hosted platform both are variables of the serving
environment file (allowed by `ah-migrate preflight`). A malformed value stops
the server from starting; no keys means every request is `401`.

**Sender verification (shared with every raw-message backend).** Agent Harbor
verifies DKIM ([RFC 6376](https://www.rfc-editor.org/rfc/rfc6376)) itself and
applies DMARC identifier alignment
([RFC 7489](https://www.rfc-editor.org/rfc/rfc7489)); SPF is not used, because
the connecting IP and envelope sender belong to the forwarder or adapter, not
the author.

- A message is **authenticated** when it has exactly one `From:` field naming
  exactly one mailbox, and a `DKIM-Signature` whose `d=` is aligned with that
  domain verifies. The authenticated identity is the `From:` domain — the value
  `email_link` allowlists check.
- A message with a header field name that is not an RFC 5322 field name
  (whitespace or a control character in it, as in `From :` or `To :`;
  [RFC 5322 §3.6.8](https://www.rfc-editor.org/rfc/rfc5322#section-3.6.8)) is
  unauthenticated (`malformed_header_field`) and no signature is evaluated:
  the verifier does not see such a field, while `mail-parser`, which the
  handlers read the message with, takes it for the field it names (a `To:`
  the signature did not cover, say). Because the syntax may be legitimate
  (the obsolete syntax of RFC 5322 §4.5), a `p=reject` is lowered to
  `quarantine` for it, as below.
- _Proposed 2026-12-11 (security fix)_: a message whose header section holds
  a line ending other than CRLF (a bare LF or a bare CR), or does not end
  where the DKIM body hash starts, is unauthenticated
  (`header_body_separator_mismatch`) and no signature is evaluated. `cfdkim`
  hashes as the body everything after the first CRLFCRLF of the message,
  while `mailparse` and `mail-parser` end the header section at the first
  blank line, which they accept terminated by a bare LF: a signed message
  rewritten as `<header section> LF <text> CRLF CRLF <body>` keeps its header
  section, its signature and its hashed body, while every handler reads a
  body that starts with `<text>` — a login link of anyone's choosing, say. So
  the header section must use CRLF line endings throughout (RFC 5322 §2.1,
  §2.2), and the offsets at which `mailparse` and `mail-parser` each start the
  body must equal the one `cfdkim` hashes from (the parsers are asked, not
  assumed to agree). Mail stored with bare-LF line endings is broken in
  transit rather than forged, so a `p=reject` is lowered to `quarantine` for
  it, as for a malformed field name.
- _Proposed 2026-12-11 (security fix)_: a message whose header fields
  `mail-parser` reads differently from `mailparse` — a different number of
  fields, or a different name at any position, names compared
  case-insensitively — is unauthenticated (`header_fields_disagree`) and no
  signature is evaluated. Both parsers end a field at a line break not
  followed by whitespace, but `mail-parser` reads each value with a parser for
  its kind of field, and one that reads past the line break hides the next
  field from the handlers alone: `mail-parser` 0.11's date parser takes a
  letter in the time-zone position of a `Date:` or `Resent-Date:` (`+A`, or
  the obsolete military zone `Z` ending the line) for the start of an
  obsolete zone name and consumes the next two bytes unchecked, the line's
  CRLF, so the field below is read as more of the date. Put between a `To:`
  of someone's choosing and the signed `To:`, it leaves the signature
  covering the original while the handlers read the added one. The parsers
  are compared rather than that defect patched, so any value either misreads
  that way is refused. The rule is checked after the field-name rule, so
  every name compared is printable US-ASCII, which `mail-parser` keeps as
  written or spells canonically. A message that dates itself with a
  single-letter zone is refused with the forged ones; as for a malformed
  field name, a `p=reject` is lowered to `quarantine` for it.
- Alignment follows the domain's DMARC `adkim=`: relaxed when it publishes no
  policy, strict when the policy lookup failed transiently. Relaxed alignment
  is approximated without a public-suffix list, by the subset that cannot let
  one party authenticate as another: the signing domain must equal the From
  domain or be a parent of it with at least two labels (whoever controls a
  parent zone controls the child anyway). A signature by a **subdomain** of the
  From domain is not aligned, because below a public suffix the subdomain
  belongs to someone else (`user.duckdns.org` must not authenticate
  `duckdns.org`); sibling subdomains are not aligned either. So the
  approximation never authenticates a message DMARC would not.
- The policy is looked up at `_dmarc.<From domain>` and then, if absent, its
  parents (the DMARCbis DNS tree walk, at most 8 queries); a parent's record
  applies its `sp=` and its `adkim=`. A message with more than 8
  `DKIM-Signature` fields is not evaluated (unauthenticated), so one message
  cannot cost an unbounded number of key lookups and body hashes.
- An unauthenticated message from a domain whose policy is `p=reject` is
  dropped (and still answered `202`: a retry cannot change the verdict) —
  unless DMARC might pass it where the approximation cannot tell: a signature
  whose domain shares the From domain's last two labels without being aligned
  here (a Mailgun-style `d=mg.example.com` for `From: …@example.com`), or more
  signatures than are evaluated. Such a message is delivered with disposition
  `quarantine` instead. Every other unauthenticated message is delivered
  marked unauthenticated, with the policy's disposition (`quarantine` / none);
  handlers that act on mail refuse unauthenticated messages. A `pct=` below
  100 applies the policy to that share of failing messages and the next-lower
  policy (reject → quarantine, quarantine → none) to the rest (RFC 7489
  §6.6.4); sampling never authenticates a message.
- A transient DNS failure while fetching an aligned signature's key, with no
  aligned signature passing, is `503` so the adapter retries. A key record
  that cannot be used (including the empty `p=` of a revoked key) is a
  permanent failure, not a retry.
- Signatures with a body-length tag (`l=`) are verified over the signed
  prefix as RFC 6376 specifies, so content appended after that prefix is not
  authenticated ([RFC 6376 §8.2](https://www.rfc-editor.org/rfc/rfc6376#section-8.2)).
  A message whose passing signature domain carries `l=` (conservatively: any
  evaluated signature of that domain) is still DKIM- and DMARC-authenticated —
  never dropped on `p=reject` — but is flagged `body_length_limited`, and the
  authenticated identity handlers trust (`authenticated_domain`) is empty for
  it. Purpose dispatch therefore treats it as unauthenticated for every
  purpose. Deciding whether `l=` happens to cover the whole body would take the
  body canonicalization `cfdkim` keeps private; legitimate senders rarely use
  `l=`, so the narrower rule costs little.
- The verifier is `ah_bot_manager::InboundMailAuthenticator`, built on the same
  `cfdkim` invocation and DMARC record parser the Email Channel uses. Every
  source of agent-mailbox mail uses it — the inbound message API, the relay
  webhooks for agent mailboxes and the IMAP source (below) — through one
  function, `InboundEmailApi::ingest`, which runs this verification, the
  `p=reject` drop and the hand-off to the dispatch seam. The Email Channel's
  own transports for a tenant's bot mailbox on the tenant's domain (its
  per-install IMAP poll loop and `POST /api/v1/chat/email/relay-webhook/{secret}`)
  are not agent-mailbox sources: they keep that channel's per-install DMARC
  override over its own DKIM verdict, under the Email Channel's rules.

**The dispatch seam.** An accepted message — raw bytes, envelope recipients
with their routes (`Mailbox` with slug and purpose, `Invalid` on the mail
domain, `ForeignDomain`, `Unconfigured`, or `Missing` when an IMAP message
names no original recipient), envelope sender, receipt time,
adapter key id, nonce and the authentication result — is handed to an
`InboundMessageSink`. The server's sink is a bounded in-process queue whose
receiver purpose dispatch takes once at startup; a full queue is `503`. Purpose
dispatch consumes the queue and is not part of ingestion, but ingestion waits
for it: the sink reports when every recipient of the message has an outcome
(handled or dropped; a `handler_failed` recipient is not settled, "Failed
handlers" below), and only then is the `202` answered and the claim
completed (step 6). The message never waits on disk for dispatch: until the
`202`, the adapter's own copy is the one that survives a restart. Logs carry
recipient counts, never addresses, because login addresses are secrets.

**Purpose dispatch.** The server (`ah-rest-server`, and the `ah` daemon,
which runs the same server) starts the dispatcher when it starts; it drains the
queue for the server's lifetime. Each envelope recipient of a message is
dispatched **independently** — its own gate, handler and outcome; a handler
that fails or panics costs only its own recipient:

| Recipient route                                       | Handler                                                                                                                                                                                                                                                            |
| ----------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `Mailbox` with `login-<token>`                        | the login mailboxes in front of `email_link`: the token (and slug) must belong to a registered login address, and the message must correlate to an open, unexpired pending login of that address's account — sender domain on its allowlist, subject shape, window |
| `Mailbox` with a named purpose                        | the Email Channel: the active `email` install whose `bot_email_address` is the recipient, through that install's dispatcher (slash commands, sender bindings, thread replies)                                                                                      |
| `Invalid`, `ForeignDomain`, `Unconfigured`, `Missing` | none: dropped                                                                                                                                                                                                                                                      |

- **Authentication gate.** Every purpose acts on content, so a recipient
  reaches a handler only when the message is authenticated over its whole body
  (`authenticated_domain`): unauthenticated and `body_length_limited` messages
  are dropped for every purpose. Handlers add their own sender checks — the
  login purpose accepts only the sender domains the pending login expects (for
  Claude, `mail.anthropic.com`), the Email Channel only bound senders.
- **Email Channel handoff.** _Proposed 2026-12-11 (security fix)_: the gate
  vouches for the `From:` domain only, as `mailparse`
  reads it and with relaxed alignment, while the Email Channel acts for the
  `From:` mailbox it reads with `mail-parser`. So the named-purpose handler
  (`EmailChannelHandler`) does not hand the dispatcher a `Pass` taken from the
  gate: it verifies the message again for that mailbox, over the
  authenticator's DNS (`InboundMailAuthenticator::verify_sender`), and hands
  over that verdict, which is the one every other path into the Email Channel
  computes ([Inbound authentication](#inbound-authentication), "Bound
  senders"): a `Pass` needs a verifying signature whose `d=` equals the
  sender's domain and the message's one `From:` mailbox, as the verifier reads
  it, to be the sender. A message whose `From:` the two parsers read as
  different mailboxes — `From: "alice@example.com" (<mallory@attacker.com>`
  is mallory's to `mailparse` and alice's to `mail-parser` — is therefore not
  a pass for either, and acts for nobody bound. A transient key failure on
  this second verification fails the handler (`handler_failed`): the message
  has passed ingestion. The failure is temporary, so it is not acknowledged:
  the request is answered `5xx`, which releases its claim, and the adapter
  keeps its copy and retries until the message is dispatched; the
  `handler_failed` audit record is what an operator sees ("Failed handlers"
  below). The gate fetched the same key moments earlier, so
  this needs DNS to fail between the two lookups. The handoff deduplicates as
  the relay webhook does ("Delivery dedup"), and takes commands from the
  `Subject:` and the body by the same rules ("Commands from the `Subject:`",
  "Commands from the body").
- **Failed handlers.** _Proposed 2026-12-26_: a recipient whose handler
  fails, for a reason that will pass or not (a panic included), is not
  settled and is audited `handler_failed`. The message is not acknowledged,
  so its source delivers it again: the inbound message API and the relay
  webhooks answer `5xx`, and the IMAP source leaves the message unseen. A
  retry repeats the whole verification order and dispatches every recipient
  again, since the replay store holds one claim per request, not one per
  recipient. The recipients already handled are not handled twice: the Email
  Channel deduplicates per install ("Delivery dedup"), and a login holds one
  mail ("Single use"). Only a command's reply that a failed dispatch had
  already sent may be sent again. An earlier delivery's pending claim fails
  the handler until it is taken over after ten minutes, so an adapter keeps
  retrying for longer than that. A message whose handler never succeeds ends
  where its source keeps undelivered mail. For the SES adapter, that is its
  failure queue. For the relay webhooks, it is the provider, which drops the
  message at its own retry limit; the `handler_failed` audit records are then
  the only trace. For the IMAP source, it is the polled mailbox. The IMAP
  source goes on with the rest of its cycle after a failed handler, so one
  such message does not hold up the mailbox. Before it tries that message
  again, it waits a minute, then twice as long after each further failure.
  The wait is counted in memory, per message, from its first failed handler,
  as for transient verdicts ("Transient verdicts" under Inbound
  authentication). A message whose handler has kept failing for a day is
  marked `\Seen` and logged at warn level with its UID. A restart starts the
  day again, so no message is given up before a day of tries. Marking the
  message unseen again replays it.
- **Unknown mailboxes.** A well-formed address with nothing behind it — an
  unknown purpose or slug (no install claims it; two claiming one mailbox is
  refused as ambiguous), a login token nobody registered — is dropped.
- **Tenant boundary.** The recipient address is the only routing key, so the
  install lookup for a named purpose spans tenants. Tenants therefore cannot
  claim an agent mailbox of the deployment's mail domain: the IMAP install
  endpoint (`POST /api/v1/chat/email/install`) refuses such a
  `bot_email_address`. Provisioning named mailboxes for tenants is not
  implemented; when it is, it must bind the slug to its tenant.
- **Shared login state.** The login registry, the pending logins and the
  login mail held for them live in the server database, not in a process, so
  any replica sharing it can receive a login mail for a login another replica
  opened, and a restart loses nothing. The hosted deployment runs several
  access-point replicas behind one tunnel and an adapter request lands on any
  of them. Two tables:
  - `inbound_login_addresses` — one row per registered login address, keyed by
    `token_sha256`, the lowercase hex SHA-256 of the canonical (lowercase)
    login token; the token is 128 random bits, so an unsalted hash is not
    invertible. The row carries the account, the slug (or none under a
    slug-less template) and when it was registered. Neither the token nor the
    address is stored. A registration lasts until it is unregistered (the
    address rotated or the account opted out): the address sits in the user's
    forwarding filter, so it has no expiry of its own.
  - `inbound_login_requests` — one row per pending login, keyed by its nonce:
    account, sender-domain allowlist, subject shape, issue and expiry times
    (milliseconds of the server clock), and the held mail, if any
    (`sealed_mail`, `held_at`). A login is consumed, closed or pruned by
    deleting its row, which deletes its held mail with it.

  Neither table has a tenant column: the receiving path runs before any
  organization is known (adapters authenticate as the deployment), exactly
  like the replay store. The token hash is the only key from mail to account,
  and correlation and consumption are scoped to that account, so account
  identifiers must be unique across the deployment.

- **Single use.** At most one message is held per pending login: holding is
  one conditional update of the login's row (`sealed_mail IS NULL`, unexpired),
  so of two deliveries racing on two replicas one is held and the other is a
  duplicate; a delivery after the login consumed it is uncorrelated. An
  unsolicited login mail (no pending login) is never held. The authenticator
  of the account — on whichever replica runs the login — takes the oldest held
  mail of that account and consumes its login in one transaction whose
  conditional delete only one taker can satisfy, so two replicas can never both
  consume it.
- **Held mail is encrypted.** The extracted text of a held mail (sender,
  subject, body, receipt time) is sealed with the key-committing AEAD of
  `ah-vault-crypto` (XChaCha20-Poly1305), the construction that seals executor
  credential grants, under the deployment's login mail key, with the login's
  nonce and account as associated data, so a sealed mail opens only for the row
  it was sealed for. The key is a runtime secret, `AH_INBOUND_LOGIN_MAIL_KEY`
  (exactly 32 bytes, hex or base64), shared by every replica and held by no
  database; it is used for nothing else, so no other component holding a
  deployment key can open held login mail. On the hosted platform it is a
  variable of the serving environment file (allowed by `ah-migrate preflight`).
  A malformed value stops the server.
  When it is unset, a server whose database is PostgreSQL and that has inbound
  mailboxes configured refuses to start (replicas could not open each other's
  mail); any other server seals with a key of its own process, which suffices
  for one process on SQLite (held mail then does not outlive a restart, and its
  login expires); when inbound mailboxes are configured it logs a warning
  naming the variable at startup. On the hosted platform no server holds
  login mail under this key: the login-mail instance (§ Adapters) seals each
  held mail to the mailbox owner's X25519 public key, and only a device or
  executor of the owner whose vault is unlocked opens it. A held mail that does not
  open with the server's key is left in place and expires with its login;
  until then the account's authenticator reports the key mismatch instead of
  taking a later held mail of the same account.
- **Bounded growth.** Every delivery to a registered login address, every
  login opened and every take deletes the logins whose window has passed,
  with their held mail, so `inbound_login_requests` is bounded by the logins
  opened per window. A held mail therefore lives at most until its
  login is consumed or closed, or until the first login-mailbox operation on
  any replica after its window ends. `inbound_login_addresses` has no window:
  it holds one small row (a token hash, an account id, a slug, a time; no
  content) per address currently registered, and is bounded by the addresses
  the credential broker keeps registered. The production entry point
  (`/api/v1/login-mailboxes`, Inbound Email M3B; Email-Login-Link-Forwarding.md
  § "Production Login-Mailbox Entry Point") therefore unregisters an address
  in the same transaction that rotates it, when the owner revokes the mailbox,
  and before `ah credentials remove` deletes the account (removal stops if
  that revoke fails, unless forced); and it caps the mailboxes per user
  (`inbound-email.max-login-mailboxes-per-user`, default 50), so a forgetful
  client cannot grow the table without bound. A registration left behind is
  never removed by the server, though it carries nothing but routing metadata
  and accepts mail only while a pending login of that mailbox is open.
- **Audit.** Every recipient, delivered or dropped, writes one row to the
  server's audit log (`audit_events`, `event_type` `inbound_email_dispatch`,
  default tenant): adapter key id (or the source: `imap`, `relay:<provider>`),
  nonce (or the source's delivery id), recipient position, route, slug and
  purpose name (`login`, never the token), the sender verdict, the From domain,
  the receipt time and the outcome (`delivered`, `handler_failed`, or a drop
  reason such as `unknown_mailbox`, `unknown_login_address`, `uncorrelated`,
  `duplicate`, `sender_not_allowed`, `unauthenticated`, `body_length_limited`,
  `foreign_domain`, `invalid_address`, `no_original_recipient`). No row carries message content or a
  recipient address.

Implementation: `ah_rest_server::inbound_email::dispatch` (the dispatcher, the
`PurposeHandler` interface, the gate and the audit record),
`inbound_email::handlers` (login and Email Channel handlers),
`inbound_email::audit` (the audit-log sink), `ah_credentials::login_mailboxes`
(the registry of login addresses, pending logins and held login mail — the
production `LoginLinkInbox` of the login-link authenticator), over
`ah_local_db::inbound_login_mailboxes` (the two tables, sealing, the atomic
hold and take).

**Adapters and sources** (downstream processing — DKIM verification by Agent
Harbor itself, DMARC alignment, parsing, purpose dispatch — is shared through
`InboundEmailApi::ingest`; setup for self-hosted deployments:
[docs/operations/inbound-email-self-hosted.md](../docs/operations/inbound-email-self-hosted.md)):

| Adapter / source                             | How mail reaches Agent Harbor                                                                                                                                                                                               | Fit                                                                                              |
| -------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| Amazon SES receipt rule + Lambda adapter     | an SES receipt rule whose recipient condition is the mail domain (it matches every address on it) stores the raw message in S3 and invokes a Lambda that posts it, with the envelope recipients, to the inbound message API | hosted platform; self-hosted deployments on AWS                                                  |
| Cloudflare Email Worker                      | an Email Routing catch-all rule → a Worker translates the Cloudflare message (`message.raw`, `message.to`, `message.from`) into the inbound message API; the catch-all exists only on a zone apex                           | self-hosted deployments whose mail domain is a Cloudflare zone apex (or a plus-address template) |
| Other thin adapters                          | e.g. an MTA delivery hook calling the same API                                                                                                                                                                              | added when a deployment needs them                                                               |
| Relay webhooks (Mailgun, SendGrid, Postmark) | deployment-level endpoints `POST /api/v1/inbound-email/relay/{mailgun/mime,sendgrid,postmark}`, each provider's own webhook authentication; raw message required                                                            | self-hosted deployments already on those providers                                               |
| IMAP                                         | a dedicated catch-all mailbox polled over IMAPS by the server (`[inbound-email.imap]`)                                                                                                                                      | simplest self-hosted setup; Google Workspace / Gmail catch-all mailboxes                         |

**The hosted receiver is Amazon SES.** The hosted address model,
`{slug}.{purpose}@mail.agent-harbor.com`, needs a receiver that accepts every
address on a subdomain of a zone whose apex mail stays with Google Workspace.
An SES receipt rule does: a recipient condition naming a domain matches every
address on that domain
([Amazon SES: receipt rules](https://docs.aws.amazon.com/ses/latest/dg/receiving-email-receipt-rules-console-walkthrough.html)).
The hosted rule names exactly `mail.agent-harbor.com`, requires TLS and runs
the spam scan; it writes the raw message to a private, KMS-encrypted S3 bucket
with a one-day expiry and invokes a Lambda adapter asynchronously. The adapter
signs the message under its own adapter key, with a nonce derived from the
message so that a retry or a replay deduplicates, and posts it to the inbound
message API. It deletes the stored copy on `202` and keeps it on `401`, `403`,
`404` or exhausted retries, which go to a failure queue for replay. The
implementation lives in the `agent-harbor/infra` repository.

Login mail is the exception: SES never receives it. The hosted login-mail
domain's MX is the AgentHarborOS login-mail instance, an attested confidential
VM ([Sensitive-Store-Key-Custody.md § An AgentHarborOS confidential VM as holder](Sensitive-Store-Key-Custody.md#an-agentharboros-confidential-vm-as-holder)).
It terminates SMTP itself (STARTTLS ends inside the TEE, and an MTA-STS policy
in `enforce` mode makes senders require TLS to it), runs the login-mail steps
of the pipeline (DKIM and DMARC, correlation, extraction) inside the instance,
and seals each held mail to its owner's public key (§ "Held mail is
encrypted"). Apart from a device or executor of the owner whose vault is unlocked, which
opens it, nothing outside the instance sees a login link or code in the clear
([Platform-Login-and-Credential-Sync.md § Threat model](Platform-Login-and-Credential-Sync.md#threat-model)).
The instance answers the sender's `250` only once the mail is sealed and
dispatched, so a sender's retry is safe: delivery is at least once.

Cloudflare Email Routing does not fit the hosted shape: its rules match either
one literal address or, with the catch-all, every address of the zone, and the
catch-all exists only for the zone apex
([Cloudflare: Email Routing addresses](https://developers.cloudflare.com/email-routing/setup/email-routing-addresses/),
[Cloudflare API: create routing rule](https://developers.cloudflare.com/api/resources/email_routing/subresources/rules/methods/create/));
a separate zone for the subdomain needs an Enterprise plan
([Cloudflare: subdomain setup](https://developers.cloudflare.com/dns/zone-setups/subdomain-setup/)).
On a subdomain it can still serve a plus-address template — one literal rule
`in@<domain>` and addresses `in+{slug}.{purpose}@<domain>` — which changes the
address model, so the hosted platform does not use it. The Cloudflare Email
Worker (`services/cloudflare/inbound-email-worker` in `agent-harbor/infra`)
remains the reference adapter for self-hosted deployments whose mail domain is
a Cloudflare apex.

**Relay webhooks.** A deployment whose mail domain's MX points at Mailgun,
SendGrid or Postmark routes all of the domain's mail to one endpoint per
provider (`ah_rest_server::inbound_email::relay`). A request is processed as:
(1) the provider's own webhook authentication with the deployment's secret —
Mailgun's HMAC over `timestamp + token` within ±5 minutes
(`AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY`), SendGrid's ECDSA signature — which
SendGrid sends only when a Parse webhook security policy with signature
verification is attached to the Parse host
([Securing your Inbound Parse Webhooks](https://www.twilio.com/docs/sendgrid/for-developers/parsing-email/securing-your-parse-webhooks)):
`X-Twilio-Email-Event-Webhook-Signature` is base64 DER ECDSA P-256 / SHA-256
over the `X-Twilio-Email-Event-Webhook-Timestamp` value followed by the raw
body, verified with the policy's public key
(`AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY`, base64 SubjectPublicKeyInfo),
and the timestamp must be within ±5 minutes — Postmark's HTTP Basic
credentials, checked before the body is read
(`AH_INBOUND_EMAIL_POSTMARK_BASIC_AUTH`, `<user>:<password>`) — `401`
otherwise, `404` when the provider is not configured;
(2) the **raw message**, required: Mailgun posts it as `body-mime` only to a
route URL ending in `mime` (hence the path), SendGrid as `email` only with
Inbound Parse's "POST the raw, full MIME message", Postmark as `RawEmail` only
with the inbound stream's "Include raw email content in JSON payload". A
payload with parsed fields only is `400`, naming the setting: a message
rebuilt from parsed fields has no verifiable DKIM signature; (3) the
**envelope recipients** from the provider's envelope fields — Mailgun
`recipient`, SendGrid `envelope.to`, Postmark `OriginalRecipient` — never
`To:`, at most 50, each a single plausible address, routed through the address
template; (4) `InboundEmailApi::ingest`. Accepted (and DMARC-dropped) mail is
`200`, as the providers expect; transient failures and a failed handler
("Failed handlers" above) `503`, which they retry;
the payload may be up to three times `max-message-bytes` plus 1 MiB (the
providers add parsed copies), the raw message itself at most
`max-message-bytes` (`413`). Audit records name the source
(`adapter_key_id` `relay:mailgun` / `relay:sendgrid` / `relay:postmark`) and a
random delivery id. Retries are not deduplicated at the door; login mail is
single-use, and the Email Channel deduplicates by the message's bytes and by
the `Message-ID` its sender's domain signed, scoped by the verified sender
([Inbound authentication](#inbound-authentication), "Delivery dedup").
_Proposed 2026-12-11 (security fix)_: a Mailgun
request's token is single-use here as well — spent for the signing key that
verified it, and charged to the deployment's own share of the server's token
store ([Inbound authentication](#inbound-authentication), "Mailgun tokens") —
and a reused token is refused `401` (a full share `503`) before anything in
the payload is used: Mailgun's signature does not cover the body, so a captured
request must not be replayed with another body and another `Message-ID`. These
routes are separate from the Email Channel's per-install relay webhook.

**IMAP source.** A self-hosted deployment can have the server poll one
**dedicated catch-all mailbox** of its mail domain over IMAPS
(`[inbound-email.imap]`; password `AH_INBOUND_EMAIL_IMAP_PASSWORD`;
`ah_rest_server::inbound_email::imap`, `ah_credentials::email_imap_source`).
IMAP has no envelope, so the routing key is a trace header the receiving
provider's final delivery agent stamps when it files the message, configured
as `inbound-email.imap.recipient-header`: `Delivered-To` (default; RFC 9228,
Gmail / Google Workspace and most delivery agents), `X-Original-To` (Postfix,
before alias or catch-all rewriting), `Envelope-To` (Exim) or
`X-Forwarded-To`. A sender can write any of these headers too, and trace
headers are prepended, so:

- only the **topmost** occurrence of the configured header — the one the
  final delivery agent added, above anything the sender or a forwarder wrote —
  is read; a deeper one is never used;
- there is **no fallback** to another header name: a header the provider does
  not stamp is wholly sender-controlled;
- `To:` and `Cc:` are **never** read;
- a message without the header, or whose topmost one is not exactly one
  address, gets the route `Missing` and is dropped and audited
  (`no_original_recipient`, route `missing`).

This is safe only on a dedicated catch-all whose provider stamps the header on
every delivery; on a shared or personal mailbox, mail that arrived another way
carries only sender-written headers. A routed address must still be a mailbox
of the template, and every purpose still requires a DKIM-authenticated sender.
Each poll opens one authenticated IMAP session and uses it for the whole
cycle — providers throttle or lock out accounts that log in repeatedly. It
fetches up to 100 unseen messages without marking them
(`UID FETCH BODY.PEEK[]`), leaving out those still waiting after a failed
handler ("Failed handlers" above), so that failing messages cannot crowd out
new mail, passes each through `InboundEmailApi::ingest` and marks it
`\Seen` (`UID STORE`, on the same session) once ingestion decided (accepted,
DMARC-dropped, or permanently unusable); a transient failure leaves it and the
rest unseen for the next poll, except a failed handler, which leaves only its
own message ("Failed handlers" above). A session failure mid-cycle (dropped
connection, timeout) ends the cycle without reconnecting, leaving every
message not yet marked unseen.
Apart from the retries of a failed handler ("Failed handlers" above), a crash
between dispatch and marking delivers a message twice at most. Audit
records carry `adapter_key_id` `imap` and `nonce` `uid-<IMAP UID>`. The server
refuses to start with an invalid `imap` table, without an address template or
without the password. Login mail from IMAP reaches the same database-backed
login mailboxes as every other source; there is no in-memory path.

**Retention.** Credential-bearing messages are never kept beyond their use;
everything else follows the channel's normal retention. The raw message is
never written to disk by ingestion or dispatch; once every recipient is
dispatched its buffer is wiped (when the dispatcher holds the only reference).
For a login mailbox only the parsed text is kept, and only while a pending
login waits for it: held encrypted in the server database (`sealed_mail`,
see "Held mail is encrypted" above) until the login's authenticator consumes
it, then deleted in the same transaction; deleted with its login when the login
is closed; and deleted when its login's window has passed, at the first
login-mailbox operation after that on any replica. In memory the text is wiped
when dropped. Copies the MIME parser makes while extracting the text are freed,
not wiped.

#### Correspondence with outside parties (EML-AREQ1–EML-AREQ3)

Stated by the operator on 2026-11-12. The motivating case: an agent that
acquires compute for an organization finds sellers, dealers and hosting
providers, writes to them from the organization's procurement mailbox, keeps
each conversation going until it ends in a quote, an order or a refusal, and
leaves to a person only the decisions and the payments. The mailbox above only
accepts mail from bound senders (Email Channel M2 drops every other sender
silently), and the Email Channel has no agent dispatch yet
([External-Conversation-Routing.md § Conversation dispatch](External-Conversation-Routing.md)),
so today a seller can neither receive an agent's message nor answer it.

##### EML-AREQ1: A reply to a thread an agent started reaches that agent `[status:approved]`

When an agent sends a message from an agent mailbox, Agent Harbor records the
message and its thread. A message from a sender with no binding that replies
to such a thread (its `In-Reply-To` or `References` names a message the
mailbox sent, and it passes the authentication gate above) is dispatched to
the agent, session or task that owns the thread, through the same
conversation dispatch path as chat. The reply reaches the owning session
itself (delivered to it if it is running, resumed if it has stopped), so the
agent that wrote the message reads the answer with the whole thread in its
context; a new task carrying the thread is started only when the owning
session can no longer be resumed. Mail from unbound senders that answers no
thread an agent started is still dropped. A counterparty who replies from
another address of the same organization, or forwards the thread to a
colleague, is matched by the thread, not by the address.

##### EML-AREQ2: An agent can start a thread with a new address `[status:approved]`

An agent can send a first message from its mailbox to an address that has no
binding, such as a dealer's sales address. The message goes out from the
organization's own domain: an organization can use a mailbox it already runs
(the IMAP/SMTP install of Email Channel M2) for this, so counterparties see a
sender they can verify. The first message to a counterparty the person has
not approved, and any message the session holds no capability for, waits on an
approval request ([Interactive-Login-Requests.md § Approval requests and session capabilities](Interactive-Login-Requests.md#approval-requests-and-session-capabilities-apr-areq1apr-areq5)).
Bounces and complaints suppress further sends to that address as they do for
bound users.

##### EML-AREQ3: Every thread an agent conducts is tracked, with its next step `[status:approved]`

Each thread an agent starts or answers on an organization's behalf has a
record the person can read in the inbox: the counterparty, what was asked,
when the last message went out, whose turn it is (waiting on them, waiting on
us, closed with an outcome), and the date of the next follow-up. A reply is
shown as new until the agent or the person has recorded what it says, and the
record keeps that summary. When a reply arrives the pending follow-up is
cancelled; when the follow-up date passes with no reply, the agent prepares a
reminder, which is sent under the same approval rules as any other message.
Follow-ups are one-shot [Scheduled Tasks](Scheduled-Tasks.md) (the `at`
trigger). The operator's interim tool, a per-request register of recipients
with `sent` and `replies_read_until` marks read from the local mail store, is
the usage pattern this replaces.

#### Inbound authentication

_Proposed 2026-12-11 (security fix)_: every rule of
this section — the credential rule, single-use Mailgun tokens, the
bound-sender DKIM rule (its opt-out disabled, below), transient verdicts,
bounces and the delivery dedup — was added by the email-relay security fix
and is implemented
(`handlers::email_relay`, `inbound_email::relay`, `ProductionEmailDispatcher`,
`dispatch_raw_email`, and the agent-mailbox handoff
`inbound_email::handlers::EmailChannelHandler`), but has not been approved. The one exception is the
binding-command rule ("Binding commands" below), _decided 2026-12-11 by
landing-mgr, pending operator review (item 108), which may loosen it_.

An Email Channel install in relay mode receives its inbound mail from
SendGrid, Mailgun or Postmark as webhooks to
`POST /api/v1/chat/email/relay-webhook/{secret}`, where `{secret}` is the
install's `install_metadata.webhook_secret`. This per-install relay is
separate from the deployment-level relay webhooks of the agent mailboxes.

**Relay credentials.** `install_metadata.relay_provider` names the provider
(`sendgrid`, `mailgun` or `postmark`). Its credentials are
`relay_signing_secret`, the HMAC-SHA256 key of SendGrid and Mailgun requests,
and `postmark_basic_user` and `postmark_basic_password`, the HTTP Basic
credentials Postmark sends.

- `relay_signing_secret` and `postmark_basic_password` are each at least 16
  printable ASCII characters without spaces, the rule the deployment-level
  relay secrets (`AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY` and the others)
  follow.
- `postmark_basic_user` is non-empty printable ASCII without spaces and
  contains no `:`, which a Basic user-id cannot contain
  ([RFC 7617 §2](https://www.rfc-editor.org/rfc/rfc7617#section-2)).
- The webhook reads the install's relay configuration on every request and
  validates it before anything in the request is used
  (`RelayCredentials::from_install_metadata`); the verifiers receive only the
  validated credentials, never the raw metadata values. An unknown
  `relay_provider` is answered `400`; missing, empty, blank or too-short
  credentials `503`, so the provider keeps the message and retries while the
  operator rotates the secret. Either is logged with an error that names the
  provider and the `install_metadata` field, never the value. An install whose
  shorter secret was accepted before this rule is refused from then on. No
  install API writes relay credentials at this revision, so the request is
  where the rule is enforced; in addition, the server logs every active
  relay-mode install (one naming a `relay_provider`, or a `transport` other
  than `imap`) that the rule refuses once at start-up, at warn level.
- No request is authenticated against an empty key or empty Basic
  credentials: with an empty `relay_signing_secret` every SendGrid and Mailgun
  request is refused, and with an empty Postmark user or password
  `Authorization: Basic Og==` (the encoding of `:`) is refused.

**Mailgun tokens.** A Mailgun webhook signature is the HMAC-SHA256, keyed
with the webhook signing key, of `timestamp + token` only; the form or
multipart body of the request is not signed
([Mailgun: Securing Webhooks](https://documentation.mailgun.com/docs/mailgun/user-manual/webhooks/securing-webhooks)).
A captured signature would therefore authenticate any body, so each verified
token is single-use:

- a timestamp more than 300 seconds from the server clock, either way, is
  refused, and so is an empty token or one longer than 256 bytes;
- a verified token is remembered, with the SHA-256 of its request body, until
  its timestamp leaves the ±300-second window. It is spent for the **signing
  key** that verified it (recorded by the key's SHA-256): a second request
  with the same token verified by the same key is refused `401` as a replay,
  whether or not its body differs, on whichever Mailgun route and for
  whichever tenant — two key holders that verify with one key (an
  organization using the deployment's Mailgun account, two organizations
  under one account) cannot replay each other's requests. The same token
  verified by another key is another request;
- the **bound** is per key holder: at most 10,000 live tokens are charged to
  each tenant, the tenant being the `org_id` of the install row the request's
  `{secret}` resolves to — never a tenant the request names; all of a
  tenant's installs draw on one share, and the deployment-level Mailgun route
  has a share of its own. While a share is full, its holder's new Mailgun
  requests are answered `503` (fail closed, logged as a full store, not as a
  replay) until its tokens age out; other holders are unaffected;
- the store is held in memory, in the server process: a restart empties it
  (a request captured just before a restart can be replayed once within its
  window), and servers behind one webhook URL each refuse only the replays
  they see themselves.

**Bound senders.** Mail from an address with an active user binding or
project binding is dispatched to the agent only when it carries an aligned
DKIM pass (`DkimResult::Pass`: a verifying signature whose `d=` is the From
domain, and which covers the whole body — a signature with a body-length tag,
`l=`, covers only a prefix and anyone holding the message can append to it,
so it counts as `Fail`). From a bound address, unsigned mail (`None`), mail
signed only by another domain (`Neutral`) and mail with a failing signature
(`Fail`) is dropped: logged at warn level, marked seen, not dispatched and not
answered (an answer would go to an address the message may have forged). The
relay webhook answers such a delivery `200`, since a retry cannot change it.
`/unbind` follows the same rule: only DKIM-pass mail revokes a binding.

The verdict is for the sender the message is handled as being from: the
`From:` address the dispatcher reads (`ParsedEmail::from`, parsed with
`mail-parser`) is passed to the verifier, which verifies the signatures of
its domain. The verdict is not `Pass` — it is `Fail` — when:

- a header field name of the message is not an RFC 5322 field name, one or
  more printable US-ASCII characters other than `:`
  ([RFC 5322 §3.6.8](https://www.rfc-editor.org/rfc/rfc5322#section-3.6.8)):
  any whitespace or control character in it, as in `From :` (the obsolete
  syntax of RFC 5322 §4.5), or a header line without a colon. The verifier
  (`mailparse`, `cfdkim`) keeps such a name as written and does not take
  `From :` for a `From:` field, while `mail-parser`, which the dispatcher
  reads the sender, `Subject:` and `Message-ID` with, strips the whitespace
  and reads the last instance: a `From :` added to any signed message of a
  shared domain would otherwise make it another user's. No signature is
  evaluated. (A message without any `DKIM-Signature` field stays `None`,
  which is never a pass either.)
- the header section does not have exactly one `From:` field naming exactly
  one mailbox, or that mailbox is not the sender the message is handled as
  being from — compared as `local@domain`, the local part case-insensitively
  and the domain case-insensitively without a trailing dot. With two fields a
  signature may cover one while the other is shown
  ([RFC 7489 §6.6.1](https://www.rfc-editor.org/rfc/rfc7489#section-6.6.1));
  with another mailbox of the same domain, the signature vouches for another
  user of a shared domain. Local parts are compared lowercased here, and so
  are the bindings' addresses and the delivery-dedup key's mailbox, although
  RFC 5321 §2.4 lets a domain treat them as case-sensitive: two mailboxes that
  differ only in case are one identity to the Email Channel.
- the message has more than one `Message-ID` field (RFC 5322 §3.6 allows
  one): a signature covers the last instance (RFC 6376 §5.4.2) while a parser
  may report another, so a field added above the signed one would change the
  message's identity without failing the signature ("Delivery dedup" below).
- the message carries more than 8 `DKIM-Signature` fields
  (`MAX_DKIM_SIGNATURES`; none is evaluated, since each costs a key lookup
  and a body hash, as the inbound-mail authenticator bounds them).
- _Proposed 2026-12-11 (security fix)_: the header section holds a line
  ending other than CRLF, or does not end where the DKIM body hash starts
  (the rule and its reason are the inbound-mail authenticator's, "Sender
  verification" above: text put between a bare-LF blank line and the next
  CRLFCRLF is body to `mail-parser` — so the first line a command is read
  from, and the text an agent is given — and header to `cfdkim`). No
  signature is evaluated.
- _Proposed 2026-12-11 (security fix)_: `mail-parser` reads other header
  fields than `mailparse` does, by name and in order (the rule and its reason
  are the inbound-mail authenticator's, "Sender verification" above: a
  `Resent-Date:` with a letter for its time zone hides the field below it
  from `mail-parser`, which the dispatcher reads the `From:`, `To:`,
  `Subject:` and `Message-ID` with). No signature is evaluated.

One message's verification, its key lookups included, is bounded to 20
seconds (`DKIM_VERIFICATION_DEADLINE`); one that runs longer is `TempError`
("Transient verdicts" below). The inbound-mail authenticator of the agent
mailboxes applies the field-name rule too: such a message is
unauthenticated (`malformed_header_field`), with a `p=reject` lowered to
`quarantine`, since the syntax may be legitimate; and the header-section
rule (`header_body_separator_mismatch`, likewise lowered); and the
header-field agreement rule (`header_fields_disagree`, likewise lowered).

_Not in effect (disabled 2026-12-11 by landing-mgr until binding lookups are
organization-scoped)_: an operator is meant to opt specific addresses out of
this rule for unsigned mail with `install_metadata.dkim_unsigned_opt_out`: a
JSON array of exact addresses (`local@domain`, compared case-insensitively;
no wildcards, display names, angle brackets or whitespace), for which `None`
and `Neutral` mail would be admitted, each admitted message logged at warn
level, `Fail` never. At this revision the setting is parsed — a malformed one
(not an array, or an entry that is not a plain address) is reported with a
warning, and a configuration carrying one still loads — but **not
honoured**: every bound sender needs a DKIM pass, for `/unbind` too, and an
install that lists addresses is logged once at warn level saying the setting
is ignored. The reason: user- and project-binding lookups and `/unbind`'s
revocation are not yet scoped by organization, so an opt-out on one
organization's install would let unsigned mail act on — or revoke — the
binding the address has in another organization. It is re-enabled once those
lookups are organization-scoped; what must land first, and how to re-enable
it, is
`issues/2026-12-11-the-email-dkim-opt-out-is-disabled-until-binding-lookups-are-organization-scoped.org`.

**Binding commands** (_decided 2026-12-11 by landing-mgr, pending operator
review (item 108), which may loosen it_). `/bind` and `/bind-project` act only
on DKIM-pass mail, whatever the opt-out says (once it is in effect): they decide whom an address acts
for, and a start token proves who minted it, not who sent the mail, so
without the pass anyone could bind any address to their own account. A
refused binding command — whatever its verdict: unsigned, `Neutral`, `Fail`
or `l=` — is refused before any other handling of failing mail (DMARC
included) and is not answered, since the only address to answer is the
unauthenticated `From:`.
Its token is **burned** — consumed without binding — because the message may
be a forgery carrying a leaked token. The refusal is logged at warn level
with a notice that names the address, the message's DKIM verdict, the AH
user who minted the token, and the remedy (enable DKIM signing for the
address's domain, mint a new token and send the command again).

**Commands from the `Subject:`** (_proposed 2026-12-11, security fix_). A slash
command is read from the `Subject:` and the first
line of the body. The `Subject:` is covered by a passing signature only when
the signature's `h=` lists it; otherwise anyone holding
a signed message can put `Subject: /unbind` (or a `/bind` with their own
token) on it without failing the signature, and the command would act for
the signed sender. So the `Subject:` of a `Pass` message counts for commands
only when a verifying signature of the sender's domain lists `Subject` in
`h=` and the message has exactly one `Subject:` field (a signature covers the
last instance, RFC 6376 §5.4.2, while a parser may read another) —
`DkimVerification::subject_signed`, answered as for the `Message-ID` ("Delivery
dedup" below: when only some of the domain's signatures list it, those are
verified again on their own). Otherwise the `Subject:` is ignored for commands
and the message is handled as ordinary mail of its sender; its `Subject:`
still reaches the agent as part of that mail (only commands are gated). A
message without a pass acts for nobody — its
binding commands are refused with their tokens burned, its `/unbind` dropped
— and its `Subject:` is read as before. The rule holds on every path: the
relay webhook, the mailbox poll loops and the agent-mailbox handoff.

**Commands from the body** (_Proposed 2026-12-11 (security fix)_). A passing
signature covers the body's bytes (the header-section rule above makes them
the bytes the dispatcher reads), but not how they are read as MIME: a
`Content-Type:` or `Content-Transfer-Encoding:` the signature's `h=` leaves
out can be added or rewritten by anyone holding the message without failing
it. A top-level `Content-Type: multipart/mixed; boundary=X`, with `X`
matching a line of the signed text (text the sender forwarded or quoted,
which someone else may have written), makes `mail-parser` — which reads the
last `Content-Type:` — read the text after that line as the body, so its
first line is whatever that someone chose; a `Content-Transfer-Encoding:`
re-encodes it likewise. So the body of a `Pass` message counts for commands
only when the message has exactly one `Content-Type:` field and at most one
`Content-Transfer-Encoding:` field, and a verifying signature of the sender's
domain lists both `Content-Type` and `Content-Transfer-Encoding` in `h=` —
the latter even when the message has no such field: listing an absent field
covers its absence (RFC 6376 §5.4), and without it one could be added. This
is `DkimVerification::body_structure_signed`, answered as `subject_signed`
is.

_Proposed 2026-12-11 (security fix)_: signing the two fields binds how the
top-level body is read, but not how the parts beneath it are when the
signature canonicalizes the body `relaxed` (`c=…/relaxed`, as Gmail, Fastmail
and Outlook.com sign): that canonicalization ignores whitespace within and at
the end of lines (RFC 6376 §3.4.4), so whoever holds the message can turn an
empty line into one of spaces without failing it. To `mail-parser` a
whitespace-only line right after a nested part's header fields continues the
last of them instead of ending them, so the part's first lines are read as
more header fields (those without a colon are dropped) and its body starts at
the next empty line. Below an inline forwarded message — Thunderbird's
`-------- Forwarded Message --------` with its `Subject:` and `From:` lines,
Apple Mail's `Begin forwarded message:` — that is the forwarded text, whose
first line its author chose. (At the top level such a line would move the
CRLFCRLF the body hash starts after, and fail the signature.) So the body
structure counts as signed only when, in addition, the text body
`mail-parser` reads from the message is the one it reads once the body's
whitespace is canonicalized as the `relaxed` canonicalization does — tabs
made spaces, runs of spaces made one, a space before a CRLF dropped —
compared line by line up to whitespace within the lines and trailing empty
lines. Every message a relaxed signature verifies on has the same canonical
body, so the body read is the canonical body's whatever whitespace was
changed; whitespace that only changes the text (a `format=flowed` line's
trailing space, an indentation-only line of HTML) is not a difference. The
check applies whatever the signature's `c=`: under `simple` it can fail only
when the sender's own MIME structure depends on such whitespace, and then only
the message's body commands are lost — its `Subject:` commands are not, nor
is its handling as ordinary mail.

Otherwise the body is ignored for commands, and the message is handled as
ordinary mail of its sender: its text still reaches the agent as it would
without a command, since only commands are gated (the agent is given the body
as `mail-parser` reads it, so its first part may be chosen as above; that
residual is recorded with the other unsigned fields below). Signers that do
not list `Content-Type` — Gmail's `h=` does not — can still send commands in
the `Subject:`, which they sign. A message without a pass reads its body as
before. The rule holds on every path: the relay webhook, the mailbox poll
loops and the agent-mailbox handoff.

The other fields the Email Channel acts on are not yet held to their
signature's `h=`: thread routing by `In-Reply-To:` / `References:`
(EML-AREQ1) and the `To:` / `Cc:` the dispatcher reads trust the fields as
parsed, signed or not; and no path checks that a message is addressed to the
bot at all, so a message a bound sender's domain signed for any other
recipient can be forwarded unchanged to the bot and is dispatched as that
sender's. That is open:
`issues/2026-12-11-email-thread-routing-and-addressing-trust-header-fields-the-signature-does-not-cover.org`.

Limitation: an address whose mail carries no DKIM signature aligned with its
own domain — for example a Microsoft 365 custom domain without custom DKIM
signing, or a distribution list that rewrites or re-signs `From:` — cannot be
bound by email, opt-out or not, and there is no non-email bind path at this
revision (`POST /api/v1/chat/start-tokens` mints a token; only mail redeems
an email token). The token's minter is not notified of a refusal either;
both are tracked as an issue.

**Transient verdicts.** When the sender domain's key cannot be fetched for a
transient reason (`DkimResult::TempError`, RFC 6376 §6.1.2 TEMPFAIL), the
message is neither trusted nor dropped: the relay webhook answers `503` and
records nothing, so the provider's retry is verified afresh (the provider's
own retry limit bounds it). The mailbox poll fetches with `BODY.PEEK[]`,
which leaves `\Seen` unset (RFC 3501 §6.4.5), and leaves such a message
unseen for a later pass. It does not verify it again on every pass: it waits
a minute (`DKIM_TEMP_ERROR_FIRST_RETRY`), then twice as long after each
further transient verdict (1, 2, 4, … minutes), and one pass verifies at most
16 such waiting messages again (`DKIM_TEMP_ERROR_RETRIES_PER_PASS`; the rest
that are due wait for the next pass). A message whose lookup has kept failing
for an hour (`DKIM_TEMP_ERROR_GIVE_UP`) is then processed as `Fail`: its last
retry falls on the hour. The hour and the backoff are counted in memory by
the poll task, per message (by its SHA-256, not its UID), from its first
transient failure: a restart starts them again, and a message gone from the
mailbox is forgotten after the next pass. A message the poll cannot parse as
MIME is marked seen and logged at warn level, not processed: left unseen, it
would be fetched again on every pass.

**Bounces.** A hard bounce marks the failed recipient's binding
delivery-failed — which suppresses every reply to it — only when it is proven
to concern mail sent to that address. A DKIM pass alone proves only the
report's sender domain (anyone with a signing mailbox can send a report naming
any address), so the report must either name the `Message-ID` of a message
this mailbox sent to the address (the agent-thread proof: the report
suppresses the address for the organization too), or come with a DKIM pass
from a domain's bounce mailbox (`MAILER-DAEMON` or `postmaster`, names an
ordinary user of a shared provider cannot register) whose domain is aligned
(equal, parent or child) with the failed recipient's domain or the bot's own.
Reports that prove neither — unsigned ones included — mark nothing and are
logged at warn level. A proven report marks only the binding of the tenant
whose mailbox received it (`install.org_id`), and replies are suppressed by
that tenant's binding only: a bounce is evidence about one tenant's mail, and
an organization that controls its own bot domain's DKIM must not be able to
silence another organization's binding of the same address.

**Delivery dedup.** The relay webhook deduplicates a delivery by the SHA-256
of the raw message, scoped by install: a provider's retry of the same message
is acknowledged without a second dispatch, a message delivered to two
installs reaches both, and a forged message reusing another's `Message-ID`
cannot suppress it. When the message's DKIM verdict is `Pass` (so it has
one `From:` mailbox, the sender, and at most one `Message-ID` field), it has
a `Message-ID` field, and a verifying signature of its From domain lists
`Message-ID` in `h=`, it is also deduplicated by that `Message-ID`, scoped by
install and by the verified `From:` mailbox (lowercased); it is a duplicate
when either key was dispatched before. Both parts of the key come from the
verifier's own parse of the message — the `Message-ID` value the signature
covers and the `From:` mailbox it matched against the sender — never from
the dispatcher's `mail-parser` reading. The byte key alone would let anyone
holding a signed message — a `/unbind` — replay it with a header added (DKIM
still passes, the bytes differ); a replay with a second `Message-ID` added is
not a pass at all ("Bound senders" above). A key can be claimed only by a
passing message from the same mailbox carrying the same signed
`Message-ID`, which only that mailbox's domain can sign: another domain, or
another user of a shared domain, signing their own message with a copied
`Message-ID` claims only their own key. Unsigned mail, and mail whose
signature does not cover `Message-ID`, has the byte key only. Mail an agent
mailbox hands to the Email Channel is deduplicated by the same two keys
(`raw_email_dedup_keys`), from its own verification (Purpose dispatch,
"Email Channel handoff"); a message delivered to the same install through
both paths is dispatched once. Because
the verifier reports only that _a_ signature of the domain verified, when
only some of the domain's signatures list `Message-ID` those are verified
again on their own. The claim is pending while the message is dispatched: a
duplicate that arrives meanwhile is answered `503` (retryable), never
acknowledged, because the first dispatch may still fail. A successful
dispatch completes the claim; a failed one releases it, so the provider's
retry is processed. A pending claim older than ten minutes (its process died
mid-dispatch) is taken over; each claim carries its own token (the time it
was written), and completing or releasing a claim acts only while the row is
still that claim's, so a claimant that was taken over can neither delete nor
complete its successor's. The dispatch of a claimed delivery is bounded to
eight minutes (`CLAIMED_DISPATCH_TIMEOUT`, two below the takeover time): one
that runs longer is cancelled and its claims released, so a delivery is never
dispatched by two claimants at once; whatever the cancelled dispatch had
already done (a reply sent) may be done again on the retry. The claim, the dispatch and the settling run in a
task of their own, so a provider that stops waiting does not abandon the
claim: the dispatch finishes and settles, and the provider's retry finds it
done (or released). A dispatch that failed after sending a command's reply
(`/help`, `/unbind`) sends that reply again on the retry.

Mail to an agent mailbox reaches an install only through the authentication
gate of purpose dispatch above, which the opt-out does not relax.

### Voice Channel

Voice serves channels in two ways. **Prepared calls** — an agent calls the user about a specific situation — are the [Voice Channel](Voice-Channel.md). **Voice memos and voice messages** are voice input on a channel, below.

#### Voice Memos and Voice Messages

<a id="async-voice-memos"></a>

_Moved here from [Voice Channel](Voice-Channel.md) § Async Voice Memos on 2026-11-21 (approved 2026-11-21 by Zahary Karadjov), with step 5 changed._

Record-and-send workflow for hands-free task submission. Suited for:

- Submitting tasks while away from keyboard (commuting, walking)
- Recording thoughts and decisions for memory storage
- Dictating feedback responses to agent requests

**Flow:**

1. User records a voice memo (`ah voice memo`, the WebUI, or the phone app:
   [Phone-PWA.md](Phone-PWA.md#voice-notes-on-the-phone)).
2. Recording is transcribed and domain-corrected.
3. Intent is parsed ([Voice Dictation Intents](Voice-Dictation-Intents.md#intent-parsing)): a
   task, feedback, a project or spec draft, or a question.
4. Parsed content is routed to the Manager Agent as a standard message.
5. A read-back is sent back through the same channel: the corrected text and, on an audio-only
   channel, a spoken one-sentence summary of what will be done
   ([Voice Read-Back](Voice-Read-Back.md)). The user's OK, a correction or cancel answers it;
   with `auto_submit = false` nothing is submitted before the OK.

_The intent names in step 3 and the example: approved 2026-11-26 by Zahary Karadjov (S-1, G8's
knock-on; relayed by voice-mgr)._

```
User speaks: "Create a new task to add rate limiting to the ACP bridge.
              Use the token bucket algorithm. Look at how we did it
              for the REST API proxy last month."

Raw ASR:     "Create a new task to add rate limiting to the a seep bridge.
              Use the token bucket algorithm. Look at how we did it
              for the rest API proxy last month."

Corrected:   "Create a new task to add rate limiting to the ACP bridge.
              Use the token bucket algorithm. Look at how we did it
              for the REST API proxy last month."

Parsed intent: {
  type: "task",
  prompt: "Add rate limiting to the ACP bridge using token bucket algorithm.
           Reference: REST API proxy rate limiting implementation.",
  references: ["ACP bridge", "REST API proxy"]
}
```

```toml
[voice.memo]
max_duration_secs = 120
auto_submit = false            # per-surface override of [voice.readback] auto_submit
save_audio = true              # keep original audio files
audio_path = ".ah/voice-memos/"
```

##### Rough Notes

<a id="rough-notes"></a>

A rough note is a voice memo recorded on the go that expects no answer: a thought, a reminder,
half an idea. It is kept as a **note draft** and distilled later, together with the other
unreviewed notes, into proposals the user reviews.

- **Capture:** the phone's voice note ([Phone-PWA.md](Phone-PWA.md#voice-notes-on-the-phone)),
  the WebUI or desktop hold-to-talk set to "note", `ah voice memo --note`, or a voice message
  to a chat bot's note command. The surface says "Noted" (a sound or a short vibration) and reads
  nothing back; nothing is committed at capture.
- **The note draft:** the corrected transcript, the time, the surface, and the session or page
  in focus if any, kept on the hub that transcribed it. Its audio and text follow
  [Voice-Transcription.md](Voice-Transcription.md#real-use-data-collection)'s directory modes
  and redaction; its audio is deleted after `retention_days`, while the transcript stays until the
  user reviews or deletes the note.
- **Ownership:** _Approved 2026-12-10 by ZK (mobile-pwa: serverOrigin, caller-own notes, notes as drafts)._ Notes are drafts, with the same sharing as
  other drafts. A note draft is a draft of its capturer's personal profile, and
  [Organizations-and-Teams.md § Resource Ownership](Organizations-and-Teams.md#resource-ownership)
  says who reaches it: its capturer, and organization operators. Any other member would reach it
  only through a share, and notes have no share action, so no other member reaches one.
  - The standard listings (the Notes page and the inbox) show only the caller's own notes.
  - An organization operator finds another member's notes on that member's profile, which lists
    them with an explicit owner filter, as that section's lists do. Not built yet: the owner
    filter and the operator's access to another member's notes.
  - An operator may read those notes and play their audio. Deleting, distilling and reviewing a
    note stay its capturer's alone.
  - On a single-user hub every note is the local owner's, so nothing is hidden.
  - On a hub with users, a credential that names no user has no notes. A note stored before the
    hub kept its user waits, `placement_pending`, for an organization owner to place it, and is
    listed to no one until then ([API.md](REST-Service/API.md#voice-input-tts-and-calls)).
- **Listing:** the WebUI's Notes page, and one inbox item per unreviewed note
  ([Inbox-Prioritization.md](Inbox-Prioritization.md#inbox-items);
  _Approved 2026-12-07 by ZK (mobile-pwa, unreviewed_note inbox item)._),
  at the priority `inbox_priority` sets.
- **Distilling:** on the user's request or schedule, the unreviewed notes are distilled into
  proposals ([Voice-Dictation-Intents.md](Voice-Dictation-Intents.md#distilling-notes)).
- **Review:** each proposal is accepted, edited or dropped in the WebUI or by voice in the inbox
  voice mode; accepting commits it as [What OK Commits](Voice-Dictation-Intents.md#what-ok-commits) says.

```toml
[voice.notes]
retention_days = 30        # audio; transcripts stay until reviewed or deleted
inbox_priority = "low"     # a new note's inbox item: low, normal or high
distil_schedule = ""       # empty: only on request; e.g. "daily 18:00"
max_duration_secs = 300
```

_Approved 2026-11-27 by Zahary Karadjov (relayed by voice-mgr; the phone proposal, rough notes)._

### Channel Registration

Users register channels with their workspace's Manager Agent using the `ah manager join` command:

```bash
ah manager join slack --webhook-url <URL> --bot-token <TOKEN>
ah manager join telegram --bot-token <TOKEN>
ah manager join email --smtp-host <HOST> --from <ADDR> --to <ADDR>
```

Channel registration stores credentials in the workspace's `.ah/` directory. The Manager Agent uses registered channels for notifications, feedback requests, and heartbeat reports according to the configured routing preferences.

To manage channels:

```bash
ah manager channels         # list registered channels
ah manager leave <channel>  # unregister a channel
```

## Channel Router

The router decides which channel(s) to use for each message based on urgency, category, and user preferences.

### Routing Algorithm

```
1. Get user's notification preferences.
2. Find preference rules matching (category, urgency).
3. Filter to channels that are currently available.
4. If no specific rule matches, use urgency-based defaults:
   - critical  → all available channels
   - high      → primary channel + fallback
   - medium    → primary channel only
   - low       → queue for next session (no push notification)
5. Adapt message format to each channel's capabilities.
6. Send to all selected channels.
```

### Notification Preferences

> The TOML block below is the **bootstrap default**. When a user has
> any DB-backed routes in `notification_routes` for the active tenant,
> those routes win and this TOML is suppressed for that user. See
> [Notification Routing](Notification-Routing.md) § TOML Bootstrap
> Preferences for the migration semantics and the
> `POST /api/v1/notification-routes/import-toml` helper.

Users configure per-channel, per-category routing:

```toml
[communication.preferences]
primary_channel = "cli"
fallback_channel = "slack"

[communication.routing]
# category = "channel:urgency_threshold"
task_completion = "slack:low"
task_failure = "slack:low, email:medium"
feedback_request = "cli:low, slack:high"
progress_update = "webui:low"
error_escalation = "slack:low, email:low"
heartbeat_report = "cli:medium"

[communication.quiet_hours]
enabled = true
start = "22:00"
end = "08:00"
timezone = "Europe/Berlin"
override_for = ["critical"]   # critical messages bypass quiet hours
```

### Message Adaptation

The router adapts message content to channel capabilities:

```typescript
interface MessageAdapter {
  /** Convert a message to the format best suited for a channel. */
  adapt(message: Message, capabilities: ChannelCapabilities): Message;
}
```

For example:

- A completion report with HTML tables sent to CLI gets converted to ASCII table.
- A feedback request sent to Slack gets interactive buttons.
- A progress update sent to email gets formatted as a digest paragraph.

## Channel Symmetry

A feedback request goes back **on the channel the task arrived on**. A user who started a task from the launcher is asked there; one who started it in a Telegram chat is asked in that chat, under the message that started it. Reaching for a different surface because it is richer makes the request arrive somewhere the user is not looking ([Design-First-Product-Development.md §Answer on the channel the task arrived on](Design-First-Product-Development.md#answer-on-the-channel-the-task-arrived-on)).

### Recording the origin

The origin is recorded, never inferred later:

1. The surface that creates a task declares the channel in `CreateTaskRequest.origin` (the launcher, through an `origin` field on the control-socket RPC that the daemon records, operator 2026-11-18; web chat from the launcher goes through the daemon's REST chat-submit endpoint) — a `ChannelOrigin` of `channel` plus, for a chat channel, `conversationId` and `threadId`. The server validates it and records it on the task (`tasks.origin`). A task created over REST without one arrived on the REST API channel and is recorded as `rest_api`.
2. When the task raises a feedback request, the server copies the task's origin onto the request (`feedback_requests.origin`) at creation. Delivery, the surface feeds and retraction read that stored value; a later change to the task does not move a request already raised.
3. A request whose task has no recorded origin, and which names none itself (`CreateFeedbackRequest.origin`), is refused with `400`. It is not defaulted to some channel: a defaulted request is a guess about where the user is.

### Delivering what the request needs

A request states what it needs from a surface (`feedback_surface_needs`): every request needs an inline reply; any attachment needs attachments; an annotatable attachment (image or rendered HTML) makes it an **annotated request**, which needs annotation; a `custom_form`, a content directory or a `url` attachment needs interactive HTML; and an `options` request with two or more candidates that carry attachments is a variant comparison. The server compares the needs with the origin channel's capabilities:

- **Served in full** (`mode: "request"`) when the channel has every capability the request needs.
- **Announced** (`mode: "announcement"`) otherwise. The channel carries the question, a plain statement of what it needs that this channel cannot show, and a link to a surface that serves it in full (the Agent Harbor app / WebUI task page, focused on the request). The request is **never silently flattened**: no reduced version of it is presented as the request, so the user is not asked a question they cannot actually answer where it appears.

In either mode, a request that shows a mockup derived from the user's own product carries the mockup's disclaimer right under the question — in the message a third-party channel receives, and as `derived` on an Agent Harbor surface's feed item — so the user meets the mockup already knowing it is one ([Agent-Feedback.md §Derived mockups](Agent-Feedback.md#derived-mockups)).

The delivery is recorded on the request as a `FeedbackChannelDelivery` (`channel`, `mode`, `needs`, `unmet`, `link`, `state`, `platformMessageId`, `deliveredAt`, `error`, `outcomeUnknown`, and on withdrawal `retractedAt` / `retraction` / `retractionAttempts`) and returned with the request. Agent Harbor's own surfaces read their deliveries from `GET /api/v1/feedback-deliveries?channel=<id>`; third-party channels are sent to through the channels the task's tenant has connected (a `ChannelRouter` built for the request from the channel store, as `send_notification` does — never a server-wide router, which would carry other tenants' bots). A channel that is not available — not connected for the tenant, disabled, or unusable (its secret does not decrypt) — records the delivery as `failed`, with the reason, and the request stays pending and reachable at its link — nothing pretends the user was told. A send the channel answers with a temporary failure (`ChannelError::Unavailable`: a network error or timeout, an HTTP 5xx, a rate limit) is recorded `failed` too, but with `outcomeUnknown: true`: such an answer does not say whether the message was posted first, which matters when the request is withdrawn ([Withdrawal retracts the delivery](#withdrawal-retracts-the-delivery)). A channel store that cannot be _read_ right now is not that: see [Delivery survives a restart](#delivery-survives-a-restart).

### Delivery survives a restart

A request is committed before it is delivered, so a server that stops in between must not leave it pending with nobody told. Delivery is therefore a durable state machine on the request (`feedback_requests.delivery_state`), not a step that happens once in the creating handler:

- **`pending`** — committed, nothing attempted. `delivery_lease_until`, when set, is a retry time: a sweep that could not plan the delivery deferred it (see "A channel store that cannot be read" below).
- **`in_flight`** — a deliverer has claimed a side effect on the channel until a lease (`delivery_lease_until`, in database time) and may have started it. Only third-party side effects are claimed — they are the ones outside the database: the send, and the retraction a withdrawal owes when the request was withdrawn while its send was in flight (see [Withdrawal retracts the delivery](#withdrawal-retracts-the-delivery)).
- **`done`** — the outcome is recorded in the request's `FeedbackChannelDelivery` (`delivered`, `failed`, later `retracted`); nothing further is attempted.

Every transition is a compare-and-set on that state, and the claim's lease is its token: a deliverer that does not win the claim does not send, and only the holder of the claim records the outcome. The creating handler, the hand-off relay and the recovery sweep all deliver through the same path, so however they race, a request is sent at most once.

A **recovery sweep** runs when the server starts and periodically after (`feedback_channels::recover_undelivered`, every 30 s). It takes:

1. **Requests never attempted** — `pending`, still pending, older than a short grace period (30 s; a younger one belongs to the handler creating it). They are delivered exactly as their creator would have delivered them, served in full or announced. Delivering to an Agent Harbor surface writes only the request's own feed record, so these are always safe to deliver.
2. **Interrupted sends** — `in_flight` with an expired lease (10 min, far longer than a platform send takes) on a request still pending. Whether the message reached the channel is unknown. What happens next depends on the channel:
   - on a channel whose sends are **idempotent** (`CommunicationChannel::idempotent_sends`) the request is sent again with the same idempotency key — the channel message id `ah-feedback:<request id>:<channel>`, stable across attempts — so the platform recognises the repeat: at least once on the wire, once on the channel;
   - on **any other channel** the delivery is **at most once**: it is recorded `failed` with `outcomeUnknown: true` and an error saying it was interrupted and may or may not have arrived, and is not sent again. The request stays pending and answerable at its link, as for any failed delivery.

   The outcome is recorded unless the request was withdrawn meanwhile, in which case the item is an owed retraction instead (3). (A request answered or expired meanwhile is recorded: nothing is owed for it, and an expired claim left behind would be in every later pass.)

3. **Owed retractions** — `in_flight` with an expired lease on a _withdrawn_ request: the request was withdrawn while a side effect on the channel was claimed and whoever held the claim stopped before retracting, or an earlier retraction failed transiently and its retry time has come. The sweep takes the claim over and retracts as [Withdrawal retracts the delivery](#withdrawal-retracts-the-delivery) describes. The request is never sent again.

No built-in third-party channel accepts an idempotency key today — Telegram's `sendMessage`, Slack's `chat.postMessage`, incoming webhooks and SMTP have none — so every interrupted third-party send is settled at most once. The choice is deliberate. A duplicated question cannot be taken back once the user has seen it twice, and the request is never lost by it: it stays pending and reachable at its link, and its failed delivery says why. The window it applies to is the platform call itself; a server that stops anywhere before the claim leaves the request `pending`, and the sweep delivers it.

**A channel store that cannot be read** is not a channel that is not connected. Delivering to a third-party channel reads the tenant's channels from the channel store first; when that read fails in a way a later attempt may not repeat — the database is unreachable or timed out, or reported an error whose code says it may pass (PostgreSQL SQL state classes 08, 40, 53, 57 and 58; SQLite busy, locked and I/O errors) — for the channel list or for the origin channel's own row (`ChannelStoreError::is_transient`, which classifies by the underlying cause, including a database failure met while loading the tenant's data key), whether the channel is connected is unknown, and nothing is decided from it:

- the creating handler (or relay pass) records nothing; the request stays `pending` and the sweep delivers it after the grace period;
- a sweep records nothing either, and **defers** the item: `delivery_lease_until` becomes a retry time 60 s ahead (`FEEDBACK_DELIVERY_RETRY_SECS`) — on a `pending` row a retry time, on an `in_flight` one a released claim that expires then — and the backlog skips it until then. An outage therefore costs each affected request one attempt a minute, never a hot loop, and deferred rows do not crowd the rest out of a pass's batch;
- a withdrawal that cannot read the channel still withdraws, and leaves the retraction owed (below).

A store error that will repeat — a secret that does not decrypt, a malformed row, a statement the database refuses (a row-security permission denial) — makes the channel unusable, and the delivery is recorded `failed` as for any channel that is not available.

The sweep runs on every deployment. It enumerates the unfinished deliveries across tenants on the background-worker database and acts on each through a store scoped to the request's organization, so every claim and every recorded outcome names the request's own tenant. On a real-hosted deployment (forced row-level security on PostgreSQL) that database login is the session delivery worker: it cannot bypass row security or sign an organization context, and its authority on `feedback_requests` is exactly the SELECT and UPDATE that post-acknowledgement finalization of feedback answers already required (the `ah_session_delivery_worker` policy, asserted at startup). The sweep needs nothing more: it lists with a SELECT, claims and records with UPDATEs, and never creates or deletes a request.

### Remote sessions

Delivery is independent of where the session runs. The user is at a workstation; the session may be on an executor on another machine. The request is delivered by the server that owns the task and its channels, on the task's origin channel, with a link to that server's surface. Content follows [Agent-Feedback.md §Content directory](Agent-Feedback.md#content-directory): when the asking session is on another executor (or the task has no workspace on the server), uploads (`PUT .../content/{path}`) go to a server-held store rather than to a path that only exists on the executor, and a content file the agent wrote in its own workspace there is served by reading it through that executor (`ReadSessionFile`), with the server's own content type and CSP. The agent authoring the request does not need to know where it runs.

#### Hand-off to another Agent Harbor server

A provider-native image launch can hand the task to another _full_ Agent Harbor server — the one running inside the launched devcontainer or VM. The originating server creates the task there over REST (`POST /api/v1/tasks`) and the agent runs against that server, so its feedback requests are raised _there_. The remote server does not have the user's channels: not the tenant's connected chat bots, and not the feeds the user's launcher and tray poll. The originating server still owns the task and its channels, so it relays:

1. **The origin travels with the hand-off.** The hand-off request carries the source task's recorded origin in `CreateTaskRequest.origin`, so the remote task records the channel the user started from instead of `rest_api`. The remote server's own delivery attempt is local to it (a third-party channel it has not connected is recorded `failed`); it is not what reaches the user.
2. **The originating server mirrors the remote requests.** While it monitors the hand-off it reads the remote task's requests (`GET /api/v1/tasks/{remoteTaskId}/feedback`) on every poll, and creates a local request on the source task for each pending one — same type, question, options, attachments, context, content directory and expiry — recording which remote request it stands for (`feedback_requests.relayed_from`; the unique `relay_key` makes mirroring idempotent across monitor restarts). The mirror is delivered like any request raised on this server: on the source task's origin channel, served in full or announced, with a link to this server's surface.
3. **Answers go where the agent waits.** An answer given on the mirror is forwarded to the remote request (`POST .../feedback/{remoteFeedbackId}/respond`) with the credentials the hand-off used, and recorded on the mirror only once the remote server accepted it; a refusal there is returned to the caller (`409` for an answer the remote request no longer accepts), and an unreachable remote server is `503`, never a recorded answer the agent will not receive.
4. **Content is read from the remote request.** A content file the mirror references and this server does not hold is read from the remote request (`GET .../content/{path}`), with this server's own content type and CSP.
5. **The mirror follows the remote request's end.** A remote request that stops being pending without an answer from here settles its mirror: answered on the remote server, the mirror records that answer; withdrawn or expired, the mirror is withdrawn and its delivery retracted as in [Withdrawal retracts the delivery](#withdrawal-retracts-the-delivery).

The originating server pulls rather than the remote server pushing because only the originating server is known to reach the other: it holds the access point and credentials it created the remote task with, while the remote server (behind an SSH tunnel for a local VM) may have no route back.

### Withdrawal retracts the delivery

Withdrawing a pending request (`DELETE /api/v1/tasks/{taskId}/feedback/{feedbackId}`) retracts its delivery from whichever channel carried it, because a stale announcement sends the user to a request that no longer exists:

- a platform that can delete messages has the announcement deleted (Telegram `deleteMessage` for the recorded message id);
- a platform that cannot (an incoming webhook) gets a withdrawal notice in the same conversation and thread;
- an Agent Harbor surface's feed reports the delivery as `retracted`, so the surface removes it.

The retraction is recorded on the request (`state: "retracted"`, `retraction: "deleted" | "notice" | "feed"`). If retraction fails, the delivery stays `delivered` with the error, rather than claiming a retraction that did not happen. How it continues depends on the failure:

- **A failure that will repeat** — the platform refuses (Telegram's "message to delete not found" or "message can't be deleted"), the channel is not connected — is final.
- **A failure that may pass** (`ChannelError::is_transient`: the channel was unreachable, timed out, answered 5xx or rate-limited) keeps the retraction owed. The failed attempt is counted in `retractionAttempts`, the error says it is retried, and the delivery stays `in_flight` with a retry time 60 s ahead, doubling with every further failure up to an hour (`retraction_retry_delay_secs`); the recovery sweep takes it over then ([Delivery survives a restart](#delivery-survives-a-restart), item 3). After `FEEDBACK_RETRACTION_MAX_ATTEMPTS` (12) failures — about six hours, inside the 48 hours Telegram lets a bot delete its message — the failure is final and the error says the retraction was given up.

**A delivery whose outcome is unknown is retracted by a notice.** A `failed` delivery with `outcomeUnknown: true` (an interrupted send settled at most once, or a send the channel answered with a temporary failure) may be in the conversation. Withdrawing its request posts a withdrawal notice there — there is no message id to delete — and records `retracted` / `notice`; a notice that cannot be posted is recorded with both reasons, and retried as above when its failure may pass. A delivery that definitely failed (`outcomeUnknown` absent) owes nothing.

**A withdrawal is retracted however it interleaves with the send.** A request can be withdrawn while its third-party send is in flight — claimed, the platform call not yet answered — when there is no message to delete yet. The retraction obligation then lives on the delivery state machine ([Delivery survives a restart](#delivery-survives-a-restart)) rather than in the withdrawing call:

- **Withdrawn while the send is claimed.** The withdrawal succeeds and leaves the claim to its holder. When the holder records the outcome, the store sees the request withdrawn: a delivery that reached the channel is recorded but stays `in_flight` under the same lease, and the holder retracts it at once (deletes the message it just posted, or posts a notice) and records the retraction, which marks it `done`. A send that failed owes nothing.
- **The holder stops before retracting** — after recording, or inside the platform call. Its lease expires and the sweep takes the item over as an owed retraction: a recorded message is deleted by its id; a send whose outcome was never recorded has no id, so a withdrawal notice is posted in the conversation — the one retraction that is right whether or not the question arrived. A notice that cannot be posted (the channel was disconnected) is recorded `failed` with both reasons.
- **The withdrawal read the request before the send was recorded** (or could not read the channel store). It saw nothing to retract, so it writes the withdrawal _without_ a delivery, and that write re-arms any delivery recorded live in between: `done` + `delivered` becomes `in_flight` with an already-expired lease. The withdrawing call then claims it and retracts it itself; if it cannot (the store is unreachable, it stops), the sweep does.

The question is still delivered at most once on a channel that cannot recognise a repeat — a withdrawn request is never sent again. The retraction is at least once: a holder that stops after the platform call but before recording it is repeated by the sweep (a second `deleteMessage` of a deleted message fails and is recorded as such; a second notice is possible). A duplicated retraction is harmless; a lost one leaves a live question for a request that no longer exists.

## Integration with Human Feedback

The [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) spec defines a Human Feedback mechanism where agents can request user input without blocking execution. Communication Channels extends this:

1. **Feedback requests** are `Message` objects with `category: "feedback_request"`.
2. They are delivered on the channel the task arrived on ([Channel Symmetry](#channel-symmetry)), served in full or announced with a link according to the channel's capabilities; preference routing does not move a feedback request away from its origin.
3. User responses arrive back through `receive()` or `subscribe()` on whichever channel they used.
4. The response is stored in the Feedback API (existing Agent Harbor REST endpoint).
5. The next agent session picks up the feedback.

This means a user who started a task in a chat could receive its feedback request in that chat, open the request from the link, respond, and the agent picks up the response — even though the agent runs in a terminal workspace, possibly on another machine.

> [Notification Routing](Notification-Routing.md) generalizes this:
> feedback requests become `NotificationKind::FeedbackRequest` and the
> legacy `/v1/feedback-*` REST endpoints delegate to the Notification
> Router. The mapping is documented in Notification Routing
> § Integration with Human Feedback; existing agents continue to use the
> legacy endpoints without modification.

## Configuration

```toml
[communication]
enabled = true
default_channel = "cli"

[communication.channels.cli]
enabled = true

[communication.channels.webui]
enabled = true

[communication.channels.slack]
enabled = false
webhook_url = ""
bot_token = ""
default_channel_id = ""

[communication.channels.email]
enabled = false
smtp_host = ""
smtp_port = 587
from_address = ""
to_address = ""

[communication.channels.voice]
enabled = false
# See Voice-Channel.md for voice-specific configuration
```

## Crate Architecture

Communication Channels are implemented as a module within `ah-core`. See [Repository Layout](Repository-Layout.md) for the full workspace map.

### Implementation in `ah-core`

The `CommunicationChannel` trait and `ChannelRouter` live in `ah-core` because they depend on Agent Harbor's task model, feedback system, and configuration infrastructure. Individual channel implementations may pull in external dependencies gated by cargo features.

```rust
// crates/ah-core/src/channels/mod.rs
pub mod cli;        // wraps existing TUI/CLI interaction
pub mod webui;      // wraps WebUI WebSocket notifications
pub mod rest;       // webhook-based channel
pub mod slack;      // feature = "slack"
pub mod email;      // feature = "email"
pub mod voice;      // delegates to ah-audio, feature = "voice"
```

The voice channel implementation in `ah-core` is a thin adapter that delegates audio processing to `ah-audio` (see [Voice Backend System → Crate Architecture](Voice-Backend-System.md#crate-architecture)). This keeps audio DSP dependencies out of `ah-core` unless the `voice` feature is enabled.

### CLI Integration (`ah-cli`)

```bash
# List configured channels and their status
ah channels list

# Test a channel
ah channels test slack --message "Hello from Agent Harbor"

# View notification preferences
ah channels preferences

# Send a manual notification
ah notify "Deployment complete" --channel slack --urgency high

# View message history
ah channels history --since "2 hours ago"
```

## Cross-References

- [Notification Routing](Notification-Routing.md) — DB-backed configuration, persistent inbox, typed responses, pluggable Sink registry, and presence-aware routing built on top of this trait
- [Manager Agent](Manager-Agent.md) — the primary sender of messages through channels
- [Voice Channel](Voice-Channel.md) — voice-specific `CommunicationChannel` implementation
- [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) — defines the Feedback mechanism that channels extend
- [External Conversation Routing](External-Conversation-Routing.md) — per-binding presence signal consumed by Notification Routing's `PresenceAware` sink
- [Agent Memory](Agent-Memory.md) — stores user communication preferences
- [Workspaces](Workspaces.md) — channels are registered per-workspace
- [Repository Layout](Repository-Layout.md) — crate placement within the workspace
