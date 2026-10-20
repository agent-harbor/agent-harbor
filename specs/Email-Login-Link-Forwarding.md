---
title: Scoped Email One-Time Login-Link Forwarding
status: Draft
last_updated: 2026-10-18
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

| Component                                                                                                                         | Status | Notes                                                                                                                                                                                                                                                     |
| --------------------------------------------------------------------------------------------------------------------------------- | ------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `InboundAddress` minting/rotation, `PendingLinkStore` nonce correlation, single-use guard                                         | ✓      | [`crates/ah-credentials/src/email_link.rs`](../crates/ah-credentials/src/email_link.rs)                                                                                                                                                                   |
| `EmailLinkAuthenticator` + `PlusEmail` autonomy gating + secret-free audit events                                                 | ✓      | [`crates/ah-credentials/src/email_link.rs`](../crates/ah-credentials/src/email_link.rs)                                                                                                                                                                   |
| IMAP catch-all source (provider-neutral half: recipient header, parsing; server polling in `ah_rest_server::inbound_email::imap`) | ✓      | [`crates/ah-credentials/src/email_imap_source.rs`](../crates/ah-credentials/src/email_imap_source.rs)                                                                                                                                                     |
| Inbound bridge: inbound message API, DKIM/DMARC verification, purpose dispatch to `email_link`                                    | ✓      | [`crates/ah-credentials/src/login_mailboxes.rs`](../crates/ah-credentials/src/login_mailboxes.rs), [`crates/ah-rest-server/src/inbound_email/`](../crates/ah-rest-server/src/inbound_email/) (M23 / CM4)                                                  |
| Hosted adapter: Amazon SES receipt rule + Lambda adapter on `mail.agent-harbor.com`                                               | ☐      | Planned (Inbound Email M6, M7)                                                                                                                                                                                                                            |
| Login addresses registered and pending logins opened by the running credential broker                                             | ✓      | The owner-scoped `/api/v1/login-mailboxes` routes, `ah credentials email-forwarding` and the `LoginMailChannel` driver seam ([§ Production Login-Mailbox Entry Point](#production-login-mailbox-entry-point); Inbound Email M3B, M23 / CM5 broker wiring) |
| Login registry and pending logins shared by every server replica                                                                  | ✓      | In the server database, held mail encrypted: [`crates/ah-local-db/src/inbound_login_mailboxes.rs`](../crates/ah-local-db/src/inbound_login_mailboxes.rs) (Inbound Email M3, gap (b))                                                                      |
| `ForwardingSetupSession` inbound auto-confirmation for mail-provider verification emails                                          | ☐      | Planned (M23 / CM5)                                                                                                                                                                                                                                       |
| Tier-1 deterministic forwarding playbooks (Gmail, Outlook/M365, Fastmail, Proton Mail)                                            | ☐      | Planned (M23 / CM5)                                                                                                                                                                                                                                       |
| Tier-2 interactive agent-driven forwarding setup (`ah browser` / `ah desktop`)                                                    | ☐      | Planned (M23 / CM5)                                                                                                                                                                                                                                       |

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

## Production Login-Mailbox Entry Point

> **Status:** ✓ Implemented
> ([Inbound Email M3B](../milestones/2026-10-15-Inbound-Email.milestones.org), 2026-10-18). It
> closes production gap (a) of Inbound Email M3 and the CM5 "broker wiring" deliverable of
> [Credential-Automation M23](../milestones/Credential-Automation.milestones.org): production
> `login-<token>` mail is consumed once a mailbox is set up and a login opened. The live Claude
> web login driving the seam unattended, `ForwardingSetupSession` and the forwarding playbooks
> remain CM5 (see "Out of scope").

Serves: CRED-AREQ4, CRED-AREQ8.

Before this entry point the inbound bridge could hold and hand out login mail, but no production
caller registered a login address, opened a pending login or took a link, so every production
`login-<token>` delivery was dropped as `unknown_login_address`. This section defines the smallest
product path that closes that gap:

1. An account's login address is minted, registered, rotated and unregistered, including when the
   account is deleted.
2. A pending login is opened for that account, with the provider's sender domains, when a re-login
   starts.
3. `EmailLinkAuthenticator` over `LoginMailboxes` resolves the login on whichever replica serves
   the driver's request.
4. An operator can run this end to end through the CLI and REST, which is what Inbound Email M7
   needs.

It reuses the existing pieces unchanged: `InboundAddress` (mint, rotate), `LoginMailboxes`
(`register`, `unregister`, `open`, `close`, the `LoginLinkInbox` take), `EmailLinkAuthenticator::resolve`,
purpose dispatch, the credentials REST owner model (`resolve_owner`: tenant plus authenticated
`user_id`), and the `ah credentials email-forwarding` command group that CLI/credentials.md
already plans.

**Out of scope.**

- **Named purposes (M3 gap (c)).** They stay out. The production Email Channel dispatcher and the
  provisioning of agent mailboxes for named purposes have a different owner (Email Channel installs
  with `transport = "inbound-api"`) and a different trust model (guessable purposes, bound senders,
  tenant-bound slugs). M7 does not need them. Nothing in the existing specs makes them part of this
  entry point. The routes below never create, claim or route a named-purpose mailbox, and a login
  address's slug claims nothing in the named-purpose namespace.
- `ForwardingSetupSession`, the Tier-1 and Tier-2 forwarding playbooks, and `--mode` values other
  than `manual`. These stay in CM5.
- Driving the live Claude web login unattended from `ah credentials refresh`. M3B ships the seam
  that a login driver calls and drives the hermetic mock `email` login class through it. Calling
  the seam from the live Claude flow is the rest of CM5.

### Who Calls What

| Component                                                                                                           | Where it runs                                                                                                                                       | Role                                                                                                                                                                       |
| ------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Login-mailbox registry (`LoginMailboxes` plus a new owner table)                                                    | The server database of the deployment whose mail domain receives the mail: the hosted access point, or a self-hosted `ah-rest-server` / `ah` daemon | Holds the token hashes, the pending logins and the sealed held mail. It is shared by every replica                                                                         |
| `/api/v1/login-mailboxes` routes                                                                                    | Any replica of that server                                                                                                                          | The only production writer of the registry and the only production caller of `EmailLinkAuthenticator`                                                                      |
| `ah credentials email-forwarding`                                                                                   | The owner's workstation                                                                                                                             | Mints, rotates, revokes and inspects mailboxes. `receive` opens a pending login and waits for its link, which serves as the operator path and as the manual-relay fallback |
| `LoginMailChannel` (new trait in `ah-credentials`), with the REST implementation `RestLoginMailChannel` in `ah-cli` | Wherever the login driver drives the browser                                                                                                        | Opens the pending login before the driver submits the provider's "email me a link" form, takes the link, and closes the login if the driver gives up                       |
| Purpose dispatch (existing)                                                                                         | The replica that receives the adapter POST                                                                                                          | Correlates and holds the mail, unchanged                                                                                                                                   |

Runtime flow:

1. The owner runs `setup`. The server mints an `InboundAddress`, registers it, and returns the
   address once. The owner adds the sender-scoped filter in their mail provider.
2. A re-login starts. The driver calls `open` with a sender profile (for example `claude`).
   **Then** it submits the provider's login form.
3. The forwarded mail reaches any replica. Dispatch holds it for the open login of that mailbox.
4. The driver polls `take`. The replica serving the poll builds `EmailLinkAuthenticator` for the
   mailbox over `LoginMailboxes` and calls `resolve`. That replica takes the held mail and
   consumes the login in one transaction, audits the take, and returns the link or code to the
   driver.
5. The driver follows the link (or enters the code) in its own browser and seals the new soft
   credential, as in [Runtime Login-Link Flow](#runtime-login-link-flow). On timeout or failure
   it calls `close`.

The link travels to the driver because only the driver's browser can follow it. The server has no
browser in this flow.

### Identity, Uniqueness and Authorization

- **Owner.** The owner of a mailbox is `(org_id, user_id)`, taken from the request's
  `TeamContext` and `AuthenticatedTenantPrincipal`, exactly as the credentials handlers resolve it.
  A request without a resolved `user_id` gets `401`.
- **Mailbox.** A mailbox is one credential account of one owner, `(owner, account)`. `account` is
  the registry account name and follows the registry rules (`validate_account_name`: 1-64
  characters, `[A-Za-z0-9]` joined by single `-` or `_`).
- **Deployment-unique account key.** A new table `inbound_login_mailbox_owners` (SQLite and
  PostgreSQL) holds `mailbox_id` (UUIDv7, primary key), `org_id`, `user_id`, `account`, `slug`,
  `created_at`, `rotated_at`, and `UNIQUE (org_id, user_id, account)`. The existing
  `inbound_login_addresses.account` and `inbound_login_requests.account` columns, and the account
  argument of `LoginMailboxes` and `EmailLinkAuthenticator`, carry the **`mailbox_id`**, never the
  account name. The key is unique across the deployment by construction, so correlation and
  consumption cannot cross accounts, users or tenants, even when two users both name an account
  `claude-work`. The migration also indexes `inbound_login_addresses (account)`. M3B only adds
  tables and indexes; it rewrites no existing row (nothing in production writes the two M3 tables).
  The owner row also records the sender profile of the mailbox's open pending login
  (`pending_profile`), because the login rows carry domains, not a profile name.
- **Tenancy.** The owner table carries `org_id` and is tenant-scoped under the hosted RLS
  guardrail: a served tenant table whose request role holds SELECT, INSERT, UPDATE and DELETE,
  reached in the owner organization's signed tenant transaction (`REQUEST_SIGNED_TENANT_TABLES`
  in `ah-migrate`). The two M3 tables stay tenant-less, because mail is routed before any organization
  is known. Every route reads the owner row under the request's tenant first, and only then
  touches the tenant-less tables by `mailbox_id`.
- **Who may act.** Only the owner may mint, rotate, revoke, inspect, open or take for a mailbox.
  An organization `owner` or `operator` role does not widen this: the mailbox is a bearer-credential
  channel, like the credentials it renews. A mailbox the caller does not own gets `404`, the same
  answer as a mailbox that does not exist.
- **Credential types.** The routes accept user sessions only: an `ah login` session JWT or a user
  API key. Executor enrollment credentials and task-, session- or agent-scoped tokens get `403`.
  A coding agent therefore never reaches the address, the mail or the link
  ([Threat Model and Security Invariants](#threat-model-and-security-invariants), agent isolation).
- **One address per mailbox.** `setup` registers the first address. `rotate` registers a fresh
  token and unregisters the previous one in one transaction. Mail to the old address is then
  `unknown_login_address`.
- **Autonomy.** Registering a mailbox is the owner's explicit opt-in to the `PlusEmail` rung for
  that account on this server. The take handler builds the authenticator with an `AutonomyPolicy`
  that grants `PlusEmail` to that `mailbox_id` only. The client-side autonomy dial decides whether
  a driver uses the channel at all.

### REST API

The routes live under `/api/v1/login-mailboxes`. They are mounted only when `[inbound-email]`
configures inbound mailboxes (`mail-domain` or `address-template`). Otherwise every route returns
`404` with problem type `inbound-mailboxes-not-configured`. Errors follow the Problem+JSON
convention of [REST-Service/API.md](REST-Service/API.md). Every response carries
`Cache-Control: no-store`.

| Method and path                                               | Body                     | Success                                                        | Notes                                                                                                                                                                      |
| ------------------------------------------------------------- | ------------------------ | -------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `POST /login-mailboxes`                                       | `{account, slug?}`       | `201 {account, slug, address, registeredAt}`                   | Mints and registers. `address` appears only here and in `rotate`. `409 login-mailbox-exists` if the account already has one; `409 login-mailbox-limit` at the per-user cap |
| `GET /login-mailboxes`                                        | —                        | `200 [{account, slug, registeredAt, rotatedAt, pendingLogin}]` | Metadata only, never an address or token. `pendingLogin` is `{nonce, profile, expiresAt}` or `null`                                                                        |
| `GET /login-mailboxes/{account}`                              | —                        | `200` (one item)                                               |                                                                                                                                                                            |
| `POST /login-mailboxes/{account}/rotate`                      | —                        | `200 {account, slug, address, registeredAt}`                   | Closes any open pending login (held mail deleted)                                                                                                                          |
| `DELETE /login-mailboxes/{account}`                           | —                        | `204`                                                          | Unregisters the address, closes the pending login, deletes the owner row, all in one transaction                                                                           |
| `POST /login-mailboxes/{account}/pending-logins`              | `{profile, ttlSeconds?}` | `201 {nonce, profile, senderDomains, expiresAt}`               | Supersedes (closes) any other open login of the mailbox                                                                                                                    |
| `POST /login-mailboxes/{account}/pending-logins/{nonce}/take` | —                        | `200 {nonce, senderDomain, link?, code?, consumedAt}`          | `204` while nothing is held yet. `410 pending-login-gone` once the login is consumed, closed, superseded or expired                                                        |
| `DELETE /login-mailboxes/{account}/pending-logins/{nonce}`    | —                        | `204`                                                          | Close. `410` if it is no longer open                                                                                                                                       |

- **Slug.** The slug defaults to the account name lowercased, with `_` mapped to `-`. The caller may
  override it within the `UserSlug` rules. A slug that would push the local part past 64 octets
  gets `400 slug-too-long`; the address is never truncated. Under a slug-less template the slug is
  ignored. A slug is cosmetic for the login purpose, because routing is by token, so slugs need
  not be unique.
- **Sender profiles.** A pending login names a profile and never raw domains, so a client cannot
  widen what a login mailbox accepts. The built-in profiles come from the
  [Per-Provider Login Email Survey](#per-provider-login-email-survey): `claude`
  (`mail.anthropic.com`), `openai` (`tm.openai.com`, `openai.com`), `cursor` (`cursor.sh`,
  `cursor.com`), and `google-forwarding-confirmation` (`google.com`, Decision 1). They carry no
  subject hint until live samples confirm one. A deployment may add
  profiles in configuration: `[[inbound-email.login-sender-profiles]]` with `name`,
  `sender-domains` and an optional `subject-contains`. Built-in names cannot be redefined, and the
  list is empty by default. M7 uses a deployment-defined `acceptance` profile for its DKIM-signed
  test mail. Self-hosted operators use the same mechanism for providers the product does not ship.
  An unknown profile gets `400 unknown-sender-profile`.
- **Window.** `ttlSeconds` defaults to 300 and must be between 60 and 900 (`400` otherwise).
- **One open login per mailbox.** Opening a pending login closes any other open login of the same
  mailbox (audited `superseded`), because a newer provider mail supersedes an older one. This is
  also what makes `take` unambiguous: `LoginLinkInbox::take_link` takes the account's oldest held
  mail, and with one open login that mail is always the path's nonce. The handler still checks
  this, and a mismatch is a `500` internal invariant failure. Two devices re-logging the same
  account at once therefore displace each other; the loser sees `410`.
- **Take.** The handler confirms that the nonce is an open login of the caller's mailbox (`410`
  otherwise). It then calls `EmailLinkAuthenticator::resolve`. `InboxError::Empty` maps to `204`.
  `InboxError::Refused` (held mail that carried no link) maps to `410` with the refusal code.
  `InboxError::Unavailable` maps to `503 login-mailbox-unavailable`. Held mail sealed under another
  replica's key maps to `503 login-mail-key-mismatch`, and the login is left for a correctly keyed
  replica.
- **Cap.** `inbound-email.max-login-mailboxes-per-user` defaults to 50 (range 1-1000). It bounds
  `inbound_login_addresses`, which has no expiry of its own (Communication-Channels.md "Bounded
  growth"). It is enforced strictly: a setup counts the owner's mailboxes and inserts under a lock
  that serializes the owner's setups (a transaction-scoped PostgreSQL advisory lock keyed by
  `(org_id, user_id)`; SQLite's writer lock), so concurrent setups never exceed it.
- Store failures are `503` with `Retry-After`. The routes are rate-limited per tenant like the
  other user routes, and they are documented in the OpenAPI contract (`ApiDoc`).

### CLI

This is the M3B subset of the planned `ah credentials email-forwarding` group
([CLI/credentials.md](CLI/credentials.md)):

```text
ah credentials email-forwarding setup <ACCOUNT> --mode manual [--slug <SLUG>] [--server <NAME|URL>]
ah credentials email-forwarding status [<ACCOUNT>] [--server <NAME|URL>]
ah credentials email-forwarding rotate <ACCOUNT> [--server <NAME|URL>]
ah credentials email-forwarding revoke <ACCOUNT> [--server <NAME|URL>]
ah credentials email-forwarding receive <ACCOUNT> --profile <NAME> [--timeout-seconds <N>] [--reveal] [--server <NAME|URL>]
```

- `--server` resolves like `ah credentials sync` (a `[servers.<name>]` entry or a URL; the default
  is the platform session's server) and authenticates with the same session.
- `setup` requires `<ACCOUNT>` to exist in the local credential registry. It records the server in
  the account's metadata (`login-mailbox-server`, which is not secret) so that removal can find the
  server later. It prints the address once, followed by the filter to create (`from:` the profile's
  sender domains); `--json` includes the address. Any `--mode` other than `manual` exits non-zero
  with "not implemented yet (CM5)".
- `status` prints metadata only. The address is not stored anywhere after `setup` prints it: the
  server keeps only the hash. An owner who loses the address rotates.
- `receive` opens a pending login, prints its nonce and expiry, polls `take` every 2 seconds, and
  closes the login on timeout (default: the login's window) or on Ctrl-C. On success it prints
  `consumed` with the sender domain and nonce. The link or code is printed only with `--reveal`,
  and only to stdout, never to logs. This is the operator path for M7 and the manual-relay fallback
  for a code-shaped mail.
- `ah credentials remove <ACCOUNT>` (and `delete`) revokes the account's mailbox on its recorded
  server **before** removing the account. If the revoke fails, removal stops with a non-zero exit
  naming the server, unless `--force` is given, in which case the CLI prints the `revoke` command
  to run later. A server answer of `404` counts as already revoked. This keeps removal from
  silently leaving a registration behind, which the server would never expire.
- **Login-driver seam.** `LoginMailChannel` has three operations: `open(profile, ttl) ->
PendingLogin {nonce, expires_at}`, `take(nonce) -> Option<ResolvedLink>`, and `close(nonce)`.
  `RestLoginMailChannel` implements it over the routes above. The email-class login driver (the
  `email` provider class of `ah-cred-test-server`) opens before it submits, takes until expiry,
  follows the link with its transport, and closes on failure.

### Audit

The server writes rows to `audit_events` under the owner's tenant, with `event_type`
`inbound_login_mailbox`. Each row records the operation (`register`, `rotate`, `unregister`,
`open`, `superseded`, `close`, `take`) and an outcome (`ok`, `empty`, `gone`, `refused:<code>`,
`unavailable`, `key_mismatch`, `forbidden`). The details hold the account name, `mailbox_id`,
slug, profile, nonce, `expiresAt` and the sender domain. A consumed take also emits the existing
`EmailLinkAuditEvent` (`email_login_link_consumed`) through a production `EmailLinkAuditSink`
backed by `audit_events`. No row carries the token, the address, the subject, the body, the link
or the code. Dispatch audit (`inbound_email_dispatch`) is unchanged.

### Security Properties

- The token and the address are never logged, never stored server-side (only the token's SHA-256
  is), and never returned except in the `setup` or `rotate` response to the owner. The response
  types redact them in `Debug`, tracing spans carry `mailbox_id` only, and no request-body or
  response-body logging covers these routes.
- The link or code is returned only by `take`, only to the owner, and only once: the take consumes
  the login in the same transaction. The CLI prints it only with `--reveal`.
- What a mailbox accepts is fixed by product or deployment profiles, never by a client. It accepts
  mail only while one owner-initiated login is open, for at most 15 minutes.
- An opaque, deployment-unique `mailbox_id` keys every tenant-less row, so no account name
  collision, tenant or user can reach another owner's mail.
- Revocation is explicit and atomic (rotate, revoke, account removal). The per-user cap bounds
  what a forgetful client can leave behind.

### Operator Acceptance Path (M7)

1. In the hosted configuration, define an `acceptance` sender profile whose `sender-domains` is
   the DKIM signing domain of the test mail (for example `agent-harbor.com`, signed by Google
   Workspace).
2. Run `ah login` against the platform, then
   `ah credentials email-forwarding setup <ACCOUNT> --mode manual` to get the address.
3. Run `ah credentials email-forwarding receive <ACCOUNT> --profile acceptance --timeout-seconds 600`.
4. Send the DKIM-signed test mail to the address. `receive` reports `consumed` once. A second
   identical mail shows up in the dispatch audit as `uncorrelated`, and `status` shows no pending
   login.
5. For the Gmail-filter check, open a `claude` login with `receive`, trigger a Claude sign-in mail
   for the account, and see it consumed. See Decision 1 for confirming the Gmail forwarding
   address.
6. Run `revoke`. Mail to the address is then dropped as `unknown_login_address`.

### Verification

They run on a SQLite file and on PostgreSQL where noted. Every SQLite run passes (reviewed
2026-10-20); the PostgreSQL legs are still to be run (Inbound Email M3B). The
only fakes are DNS and the mock provider, as in the existing inbound tests.

- `crates/ah-rest-server/tests/login_mailboxes_api.rs`:
  - `test_login_mailbox_setup_returns_address_once`: the address is returned by `setup` and
    `rotate` only. List and get never contain it. The database holds only the hash. A second
    `setup` gets `409`. After `rotate`, mail to the old address is `unknown_login_address` and
    mail to the new one is held.
  - `test_login_mailbox_end_to_end_consumed_once`: two replicas over one database (SQLite file and
    PostgreSQL). `setup` and `open` go through replica A, a signed inbound POST goes to replica B,
    and `take` through A returns the link once. A second take gets `410`, a repeat delivery is
    dropped, and the audit rows exist and contain no secrets.
  - `test_login_mailbox_owner_isolation`: an unauthenticated request gets `401`. Another user and
    another organization get `404` on every route. Two users with the same account name get
    distinct `mailbox_id`s, and mail for one is never taken by the other. An org operator role
    grants nothing. Executor and session-scoped credentials get `403`.
  - `test_login_mailbox_sender_profiles`: an unknown profile gets `400`. A deployment-defined
    profile correlates. A built-in name cannot be redefined. No route accepts raw sender domains.
  - `test_login_mailbox_open_supersedes_previous`: a second `open` closes the first and deletes its
    held mail. Taking the first gets `410`.
  - `test_login_mailbox_revoke_unregisters_and_closes`: `DELETE` unregisters the address, closes
    the pending login, deletes the held mail and the owner row.
  - `test_login_mailbox_limits_and_validation`: the per-user cap, the TTL range, the slug rules
    including `slug-too-long`, and `404 inbound-mailboxes-not-configured` on a server without
    `[inbound-email]`.
  - `test_login_mailbox_secrets_never_logged`: tracing output and audit rows captured across the
    whole flow contain neither the token, the address, the link nor the code.
- `crates/ah-local-db/tests/inbound_login_mailbox_owners.rs`:
  `inbound_login_mailbox_owners_store_postgres` (and `_sqlite`) cover the uniqueness, the atomic
  rotate (exactly one registered address, also under concurrent rotates) and the atomic delete.
- `crates/ah-cli/tests/credentials_email_forwarding.rs`:
  - `test_email_forwarding_cli_setup_receive_revoke`: the CLI runs against an in-process server.
    `setup` prints the address once, `status` prints metadata only, `receive` reports `consumed`
    after a signed delivery (and prints the link only with `--reveal`), and `revoke` works.
  - `test_credentials_remove_revokes_login_mailbox`: removal revokes first. A failed revoke blocks
    removal unless `--force`.
- `crates/ah-rest-server/tests/login_mailboxes_driver.rs`:
  `e2e_email_login_driver_over_login_mailboxes` runs the email-class login driver against
  `ah-cred-test-server` through `RestLoginMailChannel`. It opens before submitting, the signed
  forwarded mail goes through the inbound message API, the driver takes and follows the link, and
  it captures the minted token.

### Decisions

Recorded when M3B was implemented (2026-10-18).

1. **Gmail forwarding confirmation before CM5.** Gmail sends a forwarding confirmation (sender
   domain `google.com`) to the login address before its filter forwards anything, and
   `ForwardingSetupSession` is CM5. Decision: a built-in `google-forwarding-confirmation` profile
   ships in M3B. The owner runs `receive --profile google-forwarding-confirmation --reveal` and
   pastes the code or opens the link, so M7's Gmail-filter check does not wait for CM5.
2. **No client-side copy of the address.** `setup` does not seal the address as the account's
   synced `InboundAddress` factor. An owner who loses the address rotates; the factor belongs to
   the CM5 / M17 email-channel enrollment.
3. **Registration is the autonomy opt-in.** A registered mailbox grants `PlusEmail` to that
   `mailbox_id` on this server; the owner row stores no autonomy level, and the client-side
   autonomy dial decides whether a driver uses the channel at all.
4. **A second open supersedes.** Opening a pending login closes the mailbox's previous one (audited
   `superseded`); the displaced driver sees `410`.
5. **Credential types.** No new middleware was needed: task-scoped SDK tokens carry
   `SdkAuthContext` and executor recording-upload tokens carry `RecordingUploadAuthorization`, both
   already confined to their own routes; the handlers refuse either with `403` again, and a
   multi-tenant server refuses a recording token outright (`401`).
6. **Hosted tenancy.** The owner table is a served tenant table (see "Tenancy"); the platform
   repository's hosted migration test covers its forced row-level security.

**Follow-up: user deletion.** No user-deletion path exists today. When one lands, it must delete
the user's owner rows through the same atomic revoke. Until then, deleting a credential account
through the CLI is the only deletion path, and it revokes.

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
- ☐ **M23 (CM4)**: The hosted Amazon SES receiving adapter (Inbound Email M6/M7) and
  `ForwardingSetupSession`.
- ✓ **Inbound Email M3B (M23 / CM5 broker wiring)**: the production login-mailbox entry point —
  owner-scoped `/api/v1/login-mailboxes` routes, `ah credentials email-forwarding
setup|status|rotate|revoke|receive`, the `LoginMailChannel` driver seam and revocation on account
  removal ([§ Production Login-Mailbox Entry Point](#production-login-mailbox-entry-point)).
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
- [`crates/ah-credentials/src/login_mail_channel.rs`](../crates/ah-credentials/src/login_mail_channel.rs):
  the `LoginMailChannel` seam and the email-class login driver `drive_email_login`;
  [`login_sender_profiles.rs`](../crates/ah-credentials/src/login_sender_profiles.rs): the built-in
  and deployment-defined sender profiles.
- [`crates/ah-local-db/src/inbound_login_mailbox_owners.rs`](../crates/ah-local-db/src/inbound_login_mailbox_owners.rs):
  the owner table and the atomic setup, rotate, revoke, open and close over the login tables.
- [`crates/ah-rest-server/src/handlers/login_mailboxes.rs`](../crates/ah-rest-server/src/handlers/login_mailboxes.rs)
  and [`inbound_email/login_audit.rs`](../crates/ah-rest-server/src/inbound_email/login_audit.rs):
  the `/api/v1/login-mailboxes` routes, their audit rows and the production `EmailLinkAuditSink`.
- [`crates/ah-cli/src/credentials/email_forwarding.rs`](../crates/ah-cli/src/credentials/email_forwarding.rs):
  `ah credentials email-forwarding`, `RestLoginMailChannel` and the revocation `ah credentials
remove` runs first.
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
- The Inbound Email M3B tests listed under [Verification](#verification):
  [`login_mailboxes_api.rs`](../crates/ah-rest-server/tests/login_mailboxes_api.rs),
  [`login_mailboxes_driver.rs`](../crates/ah-rest-server/tests/login_mailboxes_driver.rs),
  [`inbound_login_mailbox_owners.rs`](../crates/ah-local-db/tests/inbound_login_mailbox_owners.rs)
  and [`credentials_email_forwarding.rs`](../crates/ah-cli/tests/credentials_email_forwarding.rs).
- [`crates/ah-local-db/tests/inbound_login_mailboxes.rs`](../crates/ah-local-db/tests/inbound_login_mailboxes.rs):
  the store on SQLite and PostgreSQL — sealed at rest, racing holds and takes, pruning.
