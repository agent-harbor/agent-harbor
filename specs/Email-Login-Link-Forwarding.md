---
title: Scoped Email One-Time Login-Link Forwarding
status: Draft
last_updated: 2026-10-15
related:
  - Credential-Automation.md
  - Credential-Minting-and-Sync.md
  - Hard-Credential-Enrollment-and-Transfer.md
  - Communication-Channels.md
  - Browser-Automation/Browser-Command.md
  - Computer-Use/Computer-Use.md
---

# Scoped Email One-Time Login-Link Forwarding

Serves: CRED-AREQ4, CRED-AREQ8, CRED-AREQ9
([Credential-Automation.md § Authoritative Requirements](Credential-Automation.md#authoritative-requirements)).

## Overview

Several LLM provider logins — most notably Anthropic / Claude's passwordless email sign-in link and
OpenAI / Cursor new-device verification challenges — deliver a one-time link or verification code
**by email**. Completing those challenges unattended is what enables a long-lived token or durable
browser session to be renewed automatically when it eventually expires (`LoginAutonomy::StoredFactors`
/ `PlusEmail` in [Credential-Automation.md](Credential-Automation.md)).

Granting Agent Harbor read access to the developer's entire mailbox (via IMAP credentials or
`gmail.readonly`) is an over-privileged fallback. This specification defines the **least-privilege
alternative** and its **automated multi-provider setup**:

1. **Sender-scoped forwarding channel:** the developer's mail provider forwards **only** messages
   matching the LLM provider's authenticated login/verification senders (for example,
   `from:mail.anthropic.com`) to a high-entropy, per-account Agent Harbor inbound address
   (`{slug}.login-<token>@mail.agent-harbor.com`). Agent Harbor never sees the rest of the inbox.
2. **Automated setup across email providers (`ah browser` + `ah desktop` + Inbound Auto-Confirm):**
   power users who manage many Claude Code and Codex accounts across multiple browser profiles do
   not have to click through mail-filter settings manually for each account. Agent Harbor uses the
   co-located web-mail session in each browser profile (or a desktop mail client) to register the
   forwarding address, automatically consume the mail provider's forwarding-confirmation email on
   the Agent Harbor inbound channel, and create the sender-scoped filter rule — using **shipped
   deterministic playbooks** for major email providers and **interactive agent-driven automation**
   for any other provider.

## Implementation Status

| Component                                                                                                                         | Status | Notes                                                                                                                                                                                                    |
| --------------------------------------------------------------------------------------------------------------------------------- | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `InboundAddress` minting/rotation, `PendingLinkStore` nonce correlation, single-use guard                                         | ✓      | [`crates/ah-credentials/src/email_link.rs`](../crates/ah-credentials/src/email_link.rs)                                                                                                                  |
| `EmailLinkAuthenticator` + `PlusEmail` autonomy gating + secret-free audit events                                                 | ✓      | [`crates/ah-credentials/src/email_link.rs`](../crates/ah-credentials/src/email_link.rs)                                                                                                                  |
| IMAP catch-all source (provider-neutral half: recipient header, parsing; server polling in `ah_rest_server::inbound_email::imap`) | ✓      | [`crates/ah-credentials/src/email_imap_source.rs`](../crates/ah-credentials/src/email_imap_source.rs)                                                                                                    |
| Inbound bridge: inbound message API, DKIM/DMARC verification, purpose dispatch to `email_link`                                    | ✓      | [`crates/ah-credentials/src/login_mailboxes.rs`](../crates/ah-credentials/src/login_mailboxes.rs), [`crates/ah-rest-server/src/inbound_email/`](../crates/ah-rest-server/src/inbound_email/) (M23 / CM4) |
| Hosted adapter: Cloudflare Email Routing + Email Worker on `mail.agent-harbor.com`                                                | ☐      | Planned (Inbound Email M6, M7)                                                                                                                                                                           |
| Login addresses registered and pending logins opened by the running credential broker                                             | ☐      | The bridge exposes `AppState::inbound_login_mailboxes`; no login driver uses it yet (M23 / CM5)                                                                                                          |
| Login registry and pending logins shared by every server replica                                                                  | ✓      | In the server database, held mail encrypted: [`crates/ah-local-db/src/inbound_login_mailboxes.rs`](../crates/ah-local-db/src/inbound_login_mailboxes.rs) (Inbound Email M3, gap (b))                     |
| `ForwardingSetupSession` inbound auto-confirmation for mail-provider verification emails                                          | ☐      | Planned (M23 / CM5)                                                                                                                                                                                      |
| Tier-1 deterministic forwarding playbooks (Gmail, Outlook/M365, Fastmail, Proton Mail)                                            | ☐      | Planned (M23 / CM5)                                                                                                                                                                                      |
| Tier-2 interactive agent-driven forwarding setup (`ah browser` / `ah desktop`)                                                    | ☐      | Planned (M23 / CM5)                                                                                                                                                                                      |

## Runtime Login-Link Flow

Serves: CRED-AREQ4.

1. **Provisioning:** For each account opting into email-based renewal, Agent Harbor mints a secret,
   high-entropy per-account inbound address (`{slug}.login-<opaque-token>@mail.agent-harbor.com`;
   address routing defined in [Communication-Channels.md](Communication-Channels.md) §"Inbound
   email: agent mailboxes"). A sender-scoped filter in the user's email provider forwards only
   matching login/verification emails to this address. The user retains full control and can disable
   the filter or rotate the address at any time.
2. **Initiation & Correlation:** Right before Agent Harbor submits a login or token-mint request
   that triggers an email challenge, it opens a pending login (`LoginMailboxes::open`) recording
   an initiation timestamp, a short validity window, the expected authenticated sender domain
   allowlist, and subject/shape expectations. Pending logins live in the server database, so the
   replica that receives the mail sees a login another replica opened (Communication-Channels.md
   §"Inbound email: agent mailboxes", "Shared login state").
3. **Receipt & Verification:** Forwarded mail arrives through the provider-neutral inbound message
   API ([Communication-Channels.md](Communication-Channels.md) §"Inbound email: agent mailboxes"),
   which verifies DKIM and DMARC alignment itself (SPF is not used: forwarders own the connecting
   IP and envelope sender). Purpose dispatch routes it by its envelope recipient: a
   `login-<token>` recipient goes to the login mailboxes (`ah_credentials::login_mailboxes`), which
   accept it only when the token and slug belong to a registered `InboundAddress`, the message is
   authenticated over its whole body (a DKIM signature with a body-length tag `l=` does not count),
   and it correlates to an open, unexpired `PendingLinkRequest` of that address's account — sender
   domain on the request's allowlist, subject shape, window. Accepted mail is held in the server
   database, encrypted, at most one message per pending request, until that account's
   `EmailLinkAuthenticator` takes it (`LoginMailboxes` is its `LoginLinkInbox`); everything else is
   dropped and audited without content. Taking the mail consumes its pending request in the same
   transaction, so of two replicas only one can take it; the authenticator then extracts the
   one-time magic link or verification code.
4. **Single-Use Completion:** The login driver follows the magic link or submits the verification
   code inside the executor's browser context, marks the `PendingLinkRequest` consumed (preventing
   replay), and seals the freshly minted soft credential (`LongLivedIssuedToken` or `SessionBundle`)
   into the vault.

## Automated Forwarding Setup Across Email Providers

Serves: CRED-AREQ4, CRED-AREQ9.

Setting up a sender-scoped forwarding rule manually for one account takes several minutes; repeating
it across five or ten Claude Code and Codex accounts is a major onboarding bottleneck. Because power
users typically keep each LLM account's email inbox signed in inside the same personal browser
profile (or a local desktop mail app), Agent Harbor automates the forwarding setup end to end.

### 1. Self-Completing Forwarding Verification (`ForwardingSetupSession`)

Almost every email provider (Gmail, Outlook/Microsoft 365, Fastmail, Proton Mail, Yahoo, Zoho,
iCloud) refuses to forward mail to a new target address until the owner proves control of that
destination by clicking a confirmation link or entering a verification code sent **to the target
forwarding address itself** (`{slug}.login-<token>@mail.agent-harbor.com`).

Agent Harbor eliminates this manual verification loop:

1. When forwarding setup begins for an account, Agent Harbor opens a short-lived
   `ForwardingSetupSession` scoped to that account's `InboundAddress` and the detected mail
   provider's verification sender domain (for example, `forwarding-noreply@google.com` for Gmail).
2. When the mail provider sends the forwarding-confirmation email to
   `{slug}.login-<token>@mail.agent-harbor.com`, the inbound bridge routes it to the active
   `ForwardingSetupSession`.
3. The setup handler extracts the confirmation code or confirmation URL and either:
   - Completes the confirmation URL directly over HTTP/browser transport, or
   - Returns the confirmation code to the running setup automation so it can paste the code into the
     mail provider's settings UI.
4. `ForwardingSetupSession` accepts **only** forwarding-registration verification messages while
   setup is active; it never exposes login magic-links or general mail.

### 2. Two-Tier Provider Automation Architecture

Email providers vary widely in their settings UIs and APIs. Agent Harbor therefore supports two
complementary automation tiers, selectable via `--mode auto|playbook|agent-interactive|manual`:

#### Tier 1 — Shipped Deterministic Playbooks (Full Automation for Major Providers)

For the most common email providers, Agent Harbor ships ready-to-use, tested automation playbooks
that combine provider APIs (where available) with profile-bound `ah browser` scripts
([Browser-Command.md](Browser-Automation/Browser-Command.md)):

| Email Provider            | Primary Automation Mechanism                                                                                                                                                                                                                                                                 | Step-Up / Re-Auth Handling                                                                                         |
| ------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| **Gmail (Consumer)**      | `ah browser` drives Gmail Forwarding and POP/IMAP settings (`mail.google.com`) to register `<inbound>`, auto-confirms via `ForwardingSetupSession`, keeps global forwarding **disabled**, and creates the `from:mail.anthropic.com` filter via `#settings/filters` or `gmail.settings.basic` | Surfaces `LocalDesktop` / `RemoteView` window if Google prompts for a brief "Verify it's you" passkey/password tap |
| **Google Workspace**      | Domain-wide delegated service account (`forwardingAddresses.create` + `filters.create`) when admin credentials are provided; otherwise uses the Consumer Gmail `ah browser` playbook                                                                                                         | Zero-touch with service account; same step-up surface as consumer Gmail otherwise                                  |
| **Outlook / M365**        | Microsoft Graph `mailFolders('inbox')/messageRules` API when OAuth is granted, or `ah browser` playbook driving `outlook.office.com/mail/options/mail/rules` (`From` contains `mail.anthropic.com` → `Forward to <inbound>`)                                                                 | Surfaces browser window only if Microsoft requests step-up MFA                                                     |
| **Fastmail**              | Fastmail `FilterRule` / `SieveScript` API when an API token is provided, or `ah browser` playbook driving `app.fastmail.com/settings/rules` + `ForwardingSetupSession` auto-confirm                                                                                                          | Prompts or surfaces window if Fastmail requests sudo password                                                      |
| **Proton Mail**           | `ah browser` playbook driving `mail.proton.me` Settings → Filters → Add Sieve/Custom filter (`if address :domain :is "from" "mail.anthropic.com" { redirect "<inbound>"; keep; }`) + `ForwardingSetupSession` auto-confirm                                                                   | Surfaces window if Proton prompts for password/2FA confirmation when adding the external forwarding address        |
| **Yahoo / Zoho / iCloud** | Curated `ah browser` playbooks driving the provider's Settings → Forwarding & Filter rules with `ForwardingSetupSession` auto-confirm                                                                                                                                                        | Surfaces window on provider re-auth prompt                                                                         |

> [!IMPORTANT]
> **Why Consumer Gmail uses `ah browser` for address registration:** Google restricts the REST API
> method `users.settings.forwardingAddresses.create` to Google Workspace service accounts with
> domain-wide delegation; consumer OAuth clients cannot call it. Driving the already-authenticated
> Gmail settings page via `ah browser` registers the forwarding address in seconds on any personal
> `@gmail.com` account, while `ForwardingSetupSession` auto-confirms the verification email and
> either the UI or `users.settings.filters.create` (`gmail.settings.basic`) creates the
> `from:mail.anthropic.com` filter.

#### Tier 2 — Agent-Driven Interactive Automation (Universal Fallback via `ah browser` and `ah desktop`)

When an account uses an email provider without a Tier-1 playbook (custom corporate web-mail,
self-hosted IMAP/web-mail suites, Cloudflare Email Routing, or regional providers), a native desktop
mail client (Apple Mail, Thunderbird, Outlook Desktop), or when a Tier-1 provider's web UI has
drifted, Agent Harbor delegates setup to an **interactive setup agent** driven by `ah browser`
and/or `ah desktop` ([Computer-Use.md](Computer-Use/Computer-Use.md)):

1. **Context binding:** The setup agent attaches to the AH browser profile (or personal browser
   profile copy) where the user's web-mail is open, or opens a scoped `ah desktop` session for a
   native mail application, and receives the target `<inbound>` address, the required sender
   allowlist (`mail.anthropic.com`, `tm.openai.com`, …), and a tool handle to poll
   `ForwardingSetupSession` for incoming confirmation codes.
2. **Interactive navigation with human-in-the-loop:** The agent inspects the live accessibility tree
   (`ah browser dom --accessibility` or `ah desktop`) to locate the mail client's Forwarding and
   Filter/Rule settings. The browser or desktop surface remains visible to the user (`LocalDesktop`
   or `RemoteView`) so the user can watch the agent work, complete any 2FA/password step-up prompt,
   or guide the agent if the mail provider uses non-standard terminology.
3. **Automatic confirmation handoff:** As soon as the agent adds `<inbound>` as a forwarding target,
   it queries `ForwardingSetupSession` to retrieve the verification code or link sent to `<inbound>`
   and completes the confirmation step without asking the user to check another inbox.
4. **Batch orchestration across profiles:** When a power user selects multiple browser profiles
   during onboarding or `ah credentials import --from-browser --all-profiles
--setup-email-forwarding`, Agent Harbor iterates through each profile sequentially (or in
   parallel for headless Tier-1 playbooks), reusing Tier-1 playbooks where matched and invoking
   Tier-2 interactive assistance only where human step-up or an unknown mail UI is encountered.

### 3. Mandatory Scope & Delivery Verification Gate

Before Agent Harbor marks an account's `InboundAddress` hard credential as `Verified`:

1. **Sender-scope check:** The automation verifies that the configured rule is scoped strictly to
   the provider's allowlisted login sender domains (`mail.anthropic.com`, etc.) and that global
   "forward all incoming mail" remains **off**.
2. **End-to-end probe:** Agent Harbor dispatches a synthetic verification probe (or triggers a
   harmless login-code request against the provider) and confirms that the forwarded message arrives
   at the `InboundAddress` within the correlation window.

## Threat Model and Security Invariants

Serves: CRED-AREQ4, CRED-AREQ8.

A forwarded login link or OTP is a **bearer credential**: anyone who could inject a forged login
email or read the raw link could hijack a sign-in. The implementation enforces six mandatory
controls:

- **Address secrecy and rotation:** `InboundAddress` tokens are 128-bit+ cryptographically random
  values, never logged in cleartext, and rotatable on demand (`InboundAddress::rotate`) or on
  suspected compromise.
- **DKIM/DMARC sender authentication:** only messages whose DKIM-authenticated, DMARC-aligned
  RFC5322.From domain is on the pending request's per-provider allowlist (`mail.anthropic.com`,
  etc.) are acted on; all other mail is dropped. A signature that covers only a prefix of the body
  (`l=`) does not authenticate the message for this purpose, because the unsigned tail could carry
  an attacker's link.
- **Initiation correlation:** A forwarded link or code is consumed **only** when it correlates to an
  open `PendingLinkRequest` that Agent Harbor itself initiated within the active time window.
  Unsolicited login emails — even from a genuine provider domain — are rejected as `Uncorrelated`,
  defeating attacker-initiated login-fixation attacks.
- **Single-use and short TTL:** Each `PendingLinkRequest` is consumed at most once and expires
  after a short window (default 5 minutes); replayed messages are rejected. Correlation is scoped to
  the account the inbound address belongs to, so one account's mail cannot consume another
  account's pending login.
- **Discard after use:** the raw message is never persisted and its buffer is wiped after
  dispatch. The extracted text of an accepted login mail is held, sealed under the deployment's
  login mail key (`AH_INBOUND_LOGIN_MAIL_KEY`, which no database holds), in the server database
  only until its request is consumed (deleted in the consuming transaction), closed, or expired
  (deleted at the next login-mailbox operation); in memory it is wiped when dropped. The login
  registry stores a SHA-256 of each token, never the token or the address.
- **Agent isolation:** Both `EmailLinkAuthenticator` and `ForwardingSetupSession` run inside the
  trusted credential broker outside the coding LLM agent's sandbox. A task coding agent never sees
  the inbound address, raw emails, or login links; even an interactive Tier-2 setup agent only
  receives the sanitized forwarding-registration confirmation code from `ForwardingSetupSession`,
  never subsequent login magic-links.
- **Secret-free audit log:** Every consumed link emits an `EmailLinkAuditEvent` recording account,
  provider, sender domain, and correlation outcome — structurally excluding the raw link, code, or
  message body.

## Per-Provider Login Email Survey

Confirmed sender domains and message mechanics consumed by `EmailLinkAuthenticator`:

| Provider               | Authenticated Sender Domain(s)               | Payload Shape & Cross-Device Behavior                                                                                                                                                                                                                        |
| ---------------------- | -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Anthropic / Claude** | `mail.anthropic.com` (via SendGrid DKIM/SPF) | Magic link + 6-digit verification code. Clicking the magic link in a _different_ browser context than the one that requested sign-in yields a verification code to enter on the requesting page; `EmailLinkAuthenticator` handles both link and code shapes. |
| **OpenAI / ChatGPT**   | `tm.openai.com`, `openai.com`                | 6-digit one-time verification code sent on new-device or risk-based step-up challenges.                                                                                                                                                                      |
| **Cursor**             | `cursor.sh`, `cursor.com`                    | Email magic-link or 6-digit OTP when signing in without a password or from a new device.                                                                                                                                                                     |

## Planned Changes

Tracked in
[`milestones/Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org):

- ✓ **M23 (CM4)**: Inbound bridge feeding `EmailLinkAuthenticator`: the provider-neutral inbound
  message API (adapter HMAC + timestamp + nonce), DKIM/DMARC verification and purpose dispatch to the
  login mailboxes ([Inbound Email milestones](../milestones/2026-10-15-Inbound-Email.milestones.org)
  M1-M3).
- ✓ **M23 (CM4)**: The self-hosted IMAP catch-all source and relay webhooks (Mailgun, SendGrid,
  Postmark) on the same verification and dispatch path, into the database-backed login mailboxes
  (Inbound Email M8; setup in
  [docs/operations/inbound-email-self-hosted.md](../docs/operations/inbound-email-self-hosted.md)).
- ☐ **M23 (CM4)**: The hosted Cloudflare Email Worker adapter (Inbound Email M6/M7) and
  `ForwardingSetupSession`.
- ☐ **M23 (CM5)**: `ForwardingSetupSession` auto-confirmation handler, Tier-1 deterministic
  forwarding playbooks (Gmail consumer browser-UI + `gmail.settings.basic` API, Google Workspace
  service-account API, Outlook/M365, Fastmail, Proton Mail), and Tier-2 interactive agent-driven
  `ah browser` / `ah desktop` setup workflow.

---

## Implementation

- [`crates/ah-credentials/src/email_link.rs`](../crates/ah-credentials/src/email_link.rs):
  `InboundAddress`, `PendingLinkRequest`, `EmailLinkAuthenticator`, `EmailLinkAuditEvent`, the
  `LoginLinkInbox` trait the authenticator takes links from, and — test support only (feature
  `test-support`) — the in-memory `PendingLinkStore` with `PolledLinkInbox`.
- [`crates/ah-credentials/src/email_imap_source.rs`](../crates/ah-credentials/src/email_imap_source.rs):
  the IMAP catch-all source's mailbox seam (`RawMailboxReader`), its routing key
  (`original_recipient`: the topmost configured trace header, never `To:`) and the `InboundEmail`
  parser; the server polls it in `ah_rest_server::inbound_email::imap` into the same login
  mailboxes as every other source.
- [`crates/ah-credentials/src/login_mailboxes.rs`](../crates/ah-credentials/src/login_mailboxes.rs):
  `LoginMailboxes` (registered login addresses, pending logins, correlated mail held per pending
  request), the production `LoginLinkInbox`, over
  [`crates/ah-local-db/src/inbound_login_mailboxes.rs`](../crates/ah-local-db/src/inbound_login_mailboxes.rs)
  (the shared tables, sealing, atomic hold and take).
- [`crates/ah-rest-server/src/inbound_email/dispatch.rs`](../crates/ah-rest-server/src/inbound_email/dispatch.rs)
  and [`handlers.rs`](../crates/ah-rest-server/src/inbound_email/handlers.rs): purpose dispatch of
  the inbound message API, the authentication gate, and the login handler.
- [`crates/ah-credentials/src/two_factor.rs`](../crates/ah-credentials/src/two_factor.rs):
  `AutonomyLevel::PlusEmail` policy gating and `LoginRequest` escalation fallback.

## Key Integration Tests

- [`crates/ah-credentials/tests/email_link_m4.rs`](../crates/ah-credentials/tests/email_link_m4.rs):
  `e2e_email_magic_link_completes_login_against_mock`,
  `test_email_link_rejects_uncorrelated_and_replayed`, and
  `test_email_link_gated_by_autonomy_raises_login_request`.
- [`crates/ah-rest-server/tests/inbound_email_dispatch.rs`](../crates/ah-rest-server/tests/inbound_email_dispatch.rs):
  `test_inbound_login_link_consumed_once` (a DKIM-signed Claude login mail posted to the inbound
  message API is consumed once through `email_link`; repeats and unsolicited mail are dropped),
  `test_inbound_login_unauthenticated_not_consumed`, and
  `test_inbound_body_length_tag_not_trusted`.
- [`crates/ah-rest-server/tests/inbound_login_replicas.rs`](../crates/ah-rest-server/tests/inbound_login_replicas.rs):
  `test_inbound_login_mailbox_shared_across_replicas` (two servers over one database: a login
  opened through one is fed by mail posted to the other and consumed exactly once, also under a
  concurrent race), `test_inbound_login_state_survives_restart`, and
  `test_inbound_login_held_mail_deleted_after_consume_and_expiry`.
- [`crates/ah-local-db/tests/inbound_login_mailboxes.rs`](../crates/ah-local-db/tests/inbound_login_mailboxes.rs):
  the store on SQLite and PostgreSQL — sealed at rest, racing holds and takes, pruning.
