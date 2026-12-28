---
title: Scoped Email One-Time Login-Link Forwarding
status: Draft
last_updated: 2026-10-22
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

| Component                                                                                                                         | Status | Notes                                                                                                                                                                                                                                                                                                                                                                                    |
| --------------------------------------------------------------------------------------------------------------------------------- | ------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `InboundAddress` minting/rotation, `PendingLinkStore` nonce correlation, single-use guard                                         | ✓      | [`crates/ah-credentials/src/email_link.rs`](../crates/ah-credentials/src/email_link.rs)                                                                                                                                                                                                                                                                                                  |
| `EmailLinkAuthenticator` + `PlusEmail` autonomy gating + secret-free audit events                                                 | ✓      | [`crates/ah-credentials/src/email_link.rs`](../crates/ah-credentials/src/email_link.rs)                                                                                                                                                                                                                                                                                                  |
| IMAP catch-all source (provider-neutral half: recipient header, parsing; server polling in `ah_rest_server::inbound_email::imap`) | ✓      | [`crates/ah-credentials/src/email_imap_source.rs`](../crates/ah-credentials/src/email_imap_source.rs)                                                                                                                                                                                                                                                                                    |
| Inbound bridge: inbound message API, DKIM/DMARC verification, purpose dispatch to `email_link`                                    | ✓      | [`crates/ah-credentials/src/login_mailboxes.rs`](../crates/ah-credentials/src/login_mailboxes.rs), [`crates/ah-rest-server/src/inbound_email/`](../crates/ah-rest-server/src/inbound_email/) (M23 / CM4)                                                                                                                                                                                 |
| Hosted login-mail receiver: the attested AgentHarborOS login-mail instance (never Amazon SES)                                     | ☐      | Planned: needs the AgentHarborOS confidential-VM holder ([Communication-Channels.md § Email Channel](Communication-Channels.md#email-channel); Inbound Email M7)                                                                                                                                                                                                                         |
| Login addresses registered and pending logins opened by the running credential broker                                             | ✓      | The owner-scoped `/api/v1/login-mailboxes` routes, `ah credentials email-forwarding` and the `LoginMailChannel` driver seam ([§ Production Login-Mailbox Entry Point](#production-login-mailbox-entry-point); Inbound Email M3B, M23 / CM5 broker wiring)                                                                                                                                |
| Login registry and pending logins shared by every server replica                                                                  | ✓      | In the server database, held mail encrypted: [`crates/ah-local-db/src/inbound_login_mailboxes.rs`](../crates/ah-local-db/src/inbound_login_mailboxes.rs) (Inbound Email M3, gap (b))                                                                                                                                                                                                     |
| `ForwardingSetupSession` inbound auto-confirmation for mail-provider verification emails                                          | ✓      | [`crates/ah-credentials/src/forwarding_setup/session.rs`](../crates/ah-credentials/src/forwarding_setup/session.rs) (M23 / CM5 part A; the Gmail confirmation profile)                                                                                                                                                                                                                   |
| Tier-1 playbook framework: step model, step-up pause and resume, visible-window enforcement, scope gate                           | ✓      | [`crates/ah-credentials/src/forwarding_setup/`](../crates/ah-credentials/src/forwarding_setup/) ([§ 4](#4-tier-1-playbook-contract-cm5); M23 / CM5 part A)                                                                                                                                                                                                                               |
| Tier-1 playbooks: Consumer Gmail, Google Workspace                                                                                | ◐      | UI (visible-window browser backend) and API paths implemented and tested against hermetic mocks; not yet run against a real account (M23 / CM5)                                                                                                                                                                                                                                          |
| Tier-1 playbooks: Outlook/M365, Yahoo Mail                                                                                        | ◐      | Outlook (Outlook on the web and Microsoft Graph) and Yahoo Mail (mostly the refusal with the fallbacks) implemented and tested against hermetic mocks, with the visible-window hardening; not yet run against a real account (M23 / CM5 part B)                                                                                                                                          |
| Tier-1 playbooks: Fastmail, Proton Mail                                                                                           | ◐      | Fastmail (a "Send a copy to" rule per sender domain, Settings → Filters & Rules) and Proton Mail (a forwarding rule with sender conditions, accepted through the login mailbox) implemented and tested against hermetic mocks, browser only; not yet run against a real account (M23 / CM5 part C)                                                                                       |
| Tier-2 interactive agent-driven forwarding setup (`ah browser` / `ah desktop`)                                                    | ◐      | Parts T2A and T2B implemented and tested against a hermetic custom web-mail (harness, tools, gate, arrival record, activation, scripted policy, and the LLM policy through the LLM API proxy; also in a headed real Chromium); the live-model evaluation and a run against a real web-mail are pending. Web-mail only ([§ 5](#5-tier-2-interactive-setup-agent-contract-cm5); M23 / CM5) |
| Fallbacks: manual forwarding with per-provider filter text and `verify`; opt-in IMAP read                                         | ◐      | Part T2C implemented and tested hermetically (recipes from the playbooks' label tables, `--copy`, `verify` over the gate, IMAP read over an embedded IMAP server); not yet checked against a real provider ([§ 6](#6-fallbacks-cm5); M23 / CM5 part T2C)                                                                                                                                 |
| Live Claude email-login driver (`email-forwarding login`, the orchestrator step, `--probe-trigger driver`)                        | ◐      | Implemented and tested hermetically (mock Claude-like sign-in; link, code and cross-context paths; login mailbox and IMAP read; a headed real Chromium); not yet run against claude.ai; not yet wired into `ah ask` ([§ Claude Email-Login Driver](#claude-email-login-driver-cm5); M23 / CM5)                                                                                           |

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
   allowlist, and the subject hint of its sender profile, if the profile has one. Pending logins live in the server database, so the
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

| Email Provider       | Primary Automation Mechanism                                                                                                                                                                                                                                                                                                                                                                                                       | Step-Up / Re-Auth Handling                                                                                         |
| -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| **Gmail (Consumer)** | `ah browser` drives Gmail Forwarding and POP/IMAP settings (`mail.google.com`) to register `<inbound>`, auto-confirms via `ForwardingSetupSession`, keeps global forwarding **disabled**, and creates the `from:mail.anthropic.com` filter via `#settings/filters` or `gmail.settings.basic`                                                                                                                                       | Surfaces `LocalDesktop` / `RemoteView` window if Google prompts for a brief "Verify it's you" passkey/password tap |
| **Google Workspace** | Domain-wide delegated service account (`forwardingAddresses.create` + `filters.create`) when admin credentials are provided; otherwise uses the Consumer Gmail `ah browser` playbook                                                                                                                                                                                                                                               | Zero-touch with service account; same step-up surface as consumer Gmail otherwise                                  |
| **Outlook / M365**   | Microsoft Graph `POST /me/mailFolders/inbox/messageRules` (`MailboxSettings.ReadWrite`) when the operator signs in to Graph, or `ah browser` playbook driving Outlook on the web Settings → Mail → Rules: sender address includes `@mail.anthropic.com` → **Redirect to** `<inbound>` (redirect, not forward, so the original signed message arrives; [§ 4](#outlook--microsoft-365-playbook-part-b))                              | Surfaces browser window only if Microsoft requests step-up MFA                                                     |
| **Fastmail**         | `ah browser` playbook driving Settings → Filters & Rules: a rule "From contains `@mail.anthropic.com`" → **Send a copy to** `<inbound>` (the original message; Fastmail confirms no destination). Fastmail's API tokens reach no rules or Sieve scripts, so there is no API path ([§ 4](#fastmail-playbook-part-c))                                                                                                                | Surfaces window if Fastmail asks for the password again                                                            |
| **Proton Mail**      | `ah browser` playbook driving Settings → Forward and auto-reply → Forward emails: a forwarding rule to `<inbound>` with the condition "the sender contains `@mail.anthropic.com`" (paid plans; Proton's Sieve has no `redirect`), accepted by `ForwardingSetupSession` auto-confirm; the operator accepts that forwarding outside Proton turns off its end-to-end encryption for the address ([§ 4](#proton-mail-playbook-part-c)) | Surfaces window if Proton prompts for password/2FA confirmation                                                    |
| **Yahoo Mail**       | `ah browser` playbook: configures forwarding only when the account's filter editor offers a per-sender forward action whose destination can be verified without turning on mailbox-wide forwarding (`ForwardingSetupSession` auto-confirm); mailbox-wide forwarding (Yahoo Mail Plus only) is never enabled. Otherwise it stops and offers the fallbacks ([§ 4](#yahoo-mail-playbook-part-b))                                      | Surfaces window on Yahoo's re-auth (account key or password) prompt                                                |
| **Zoho / iCloud**    | Curated `ah browser` playbooks driving the provider's Settings → Forwarding & Filter rules with `ForwardingSetupSession` auto-confirm (beyond the M23 Tier-1 set)                                                                                                                                                                                                                                                                  | Surfaces window on provider re-auth prompt                                                                         |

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

The contract is [§ 5](#5-tier-2-interactive-setup-agent-contract-cm5) (M23 design, 2026-10-21). It
narrows this sketch: web-mail only (rules in native desktop clients run in the client and cannot
forward unattended); a closed tool set on the visible setup window instead of `ah browser dom`;
the login address and the confirmation code never shown to the model; and one visible window at a
time, never headless.

### 3. Mandatory Scope & Delivery Verification Gate

Before Agent Harbor marks an account's `InboundAddress` hard credential as `Verified`:

1. **Sender-scope check:** The automation verifies that the configured rule is scoped strictly to
   the provider's allowlisted login sender domains (`mail.anthropic.com`, etc.) and that global
   "forward all incoming mail" remains **off**.
2. **End-to-end probe:** Agent Harbor dispatches a synthetic verification probe (or triggers a
   harmless login-code request against the provider) and confirms that the forwarded message arrives
   at the `InboundAddress` within the correlation window.

The exact checks, and how a playbook reports a failed gate, are defined in
[§ 4 "Scope and delivery verification step"](#scope-and-delivery-verification-step). Tier 2, whose
rule no deterministic reader knows, adds a harness read-back, operator confirmation, and a
positive and a negative delivery probe, and keeps the channel inactive until they pass
([§ 5 "Tier-2 scope and delivery verification gate"](#tier-2-scope-and-delivery-verification-gate)).

### 4. Tier-1 Playbook Contract (CM5)

> **Status:** ◐ Partially implemented (Credential-Automation M23, parts A, A2, B and C,
> 2026-10-20). The framework (step model, step-up pause and resume, visible-window enforcement,
> `ForwardingSetupSession`, the verification step), the Consumer Gmail and Google Workspace
> playbooks (Gmail settings UI and Gmail API paths), the Outlook / Microsoft 365 and Yahoo Mail
> playbooks (part B), the Fastmail and Proton Mail playbooks (part C), and the production
> visible-window browser backend that drives the settings UI
> ([Visible-window browser backend](#visible-window-browser-backend)) are implemented and tested
> against hermetic mocks; the CLI runs both `--via browser` (the default) and `--via api` (see
> [Playbook CLI](#playbook-cli)). No playbook has been run against a real account yet: the
> locators follow the labels of each provider's settings pages as documented, and the interactive
> live verification of M23 confirms them and corrects `GmailUiLocators`, `OutlookUiLocators`,
> `YahooUiLocators`, `FastmailUiLocators` and `ProtonUiLocators`.
>
> **Part A2 (implemented 2026-10-20):** the production browser backend `ElectronSetupBrowser`,
> reading the forwarding state by accessible role, name and text
> ([Reading the settings pages](#reading-the-settings-pages)), the Gmail-like hermetic mock,
> hermetic tests that drive the real backend in a headed real Chromium
> ([Testing the browser backend](#testing-the-browser-backend)), and one JSON document from
> `setup --mode playbook --json` ([JSON output](#json-output)). The sections and bullets marked
> "Part A2" describe this behaviour; [Part A2 implementation notes](#part-a2-implementation-notes)
> lists where the implementation settles details this section left open.
>
> **Part B (implemented 2026-10-20, hermetic):** the Outlook / Microsoft 365 and Yahoo Mail
> playbooks ([Outlook / Microsoft 365 playbook](#outlook--microsoft-365-playbook-part-b) and
> [Yahoo Mail playbook](#yahoo-mail-playbook-part-b)), and two checks that the visible-window
> backend lacked: a window placed off-screen, and a browser that a wrapper made headless
> ([Visible-window hardening](#visible-window-hardening-part-b)). The CLI options that part B
> adds are marked "part B" in [Playbook CLI](#playbook-cli). [Part B implementation
> notes](#part-b-implementation-notes) lists where the implementation settles details these
> sections left open, and the operator decisions taken on their open questions.
>
> **Part C (implemented 2026-10-20, hermetic):** the Fastmail and Proton Mail playbooks
> ([Fastmail playbook](#fastmail-playbook-part-c) and
> [Proton Mail playbook](#proton-mail-playbook-part-c)), both browser only: Fastmail exposes no
> rules or Sieve to API tokens, and Proton publishes no settings API. They correct the part A
> sketch in [Provider playbooks](#provider-playbooks): Fastmail has no JMAP Sieve path and
> confirms no destination (a `RuleOnly` provider), and Proton's Sieve has no `redirect`, so Proton
> uses its forwarding rules with sender conditions. The CLI options that part C adds are marked
> "part C" in [Playbook CLI](#playbook-cli); [Part C implementation
> notes](#part-c-implementation-notes) lists where the implementation settles details. With part C
> every Tier-1 provider has a shipped playbook; none has run against a real account.

Serves: CRED-AREQ4, CRED-AREQ8, CRED-AREQ9.

This section is the contract every Tier-1 playbook implements. It lives in
`ah_credentials::forwarding_setup` (library-first: the CLI is one caller).

#### Playbook CLI

```text
ah credentials email-forwarding setup <ACCOUNT> --mode playbook --provider <PROVIDER>

DESCRIPTION: Set up the account's login mailbox, then configure a sender-scoped forwarding rule
             in the account's mail provider with a shipped playbook.

OPTIONS:
  --provider <PROVIDER>              gmail | google-workspace | outlook | yahoo | fastmail | proton
  --via <browser|api>                The settings UI in a visible browser window (default), or the
                                     provider API
  --sender-profile <NAME>            The sender profile(s) whose domains the rule forwards
                                     (repeatable; default: claude)
  --browser-profile <NAME>           --via browser: drive the web-mail in this existing Agent
                                     Browser Profile and keep its session (default: a throw-away
                                     profile the operator signs in to during the run)
  --gmail-access-token-file <FILE>   Consumer Gmail API path: an OAuth access token granted
                                     gmail.settings.basic (read from the file, never echoed)
  --service-account-key <FILE>       Google Workspace API path: a service-account key with
                                     domain-wide delegation
  --workspace-user <EMAIL>           Google Workspace API path: the mailbox the service account
                                     acts as
  --microsoft-account <personal|work>
                                     --provider outlook (part B, required): an Outlook.com
                                     personal account, or a Microsoft 365 work or school account
  --graph-access-token-file <FILE>   Outlook API path (part B): a Microsoft Graph access token
                                     granted MailboxSettings.ReadWrite (read from the file, never
                                     echoed)
  --graph-device-code                Outlook API path (part B): sign in to Graph with the OAuth
                                     device authorization grant instead of a token file
  --graph-client-id <ID>             --graph-device-code (part B, required): the application
                                     (client) id of an Entra app registration that allows public
                                     client flows
  --proton-accept-e2ee-off           --provider proton (part C, required): accept that Proton
                                     turns off end-to-end encryption for mail to and from the
                                     forwarded address while a rule forwards it outside Proton
  --step-up-timeout-seconds <N>      How long to wait for the operator at a step-up prompt
                                     (default 600, range 30-3600)
  --slug <SLUG>                      As for --mode manual
  --server <NAME|URL>                As for --mode manual
```

- `setup` validates every playbook option first, then creates the login mailbox exactly as
  `--mode manual` does (and prints the address once). It then runs the playbook with that address
  and prints the playbook's report. A playbook that fails after the mailbox exists leaves the
  mailbox in place and reports the changes it made at the provider.
- There is **no option that hides the browser window**. See
  [Visible-window requirement](#visible-window-requirement).
- A request that cannot run exits non-zero **before** the mailbox is created, so it leaves
  nothing behind: a provider whose playbook is not implemented yet ("the playbook for
  `<provider>` is not implemented yet"), a missing API credential, an unknown sender profile, or
  a step-up timeout out of range. `--via browser` (the default) adds the browser preflight below.
- **Part A2: `--via browser` order.** `setup` validates the options, then runs the browser
  preflight (a display the operator can see, the automation host, a Chromium-family browser, the
  `--browser-profile` and its lock). It then **opens the setup window and verifies that it is
  visible** before it creates the login mailbox, because the window needs no inbound address. A
  missing display, browser or profile, a profile already in use, or a window that cannot be shown
  therefore exits non-zero before anything is created, like the refusals above. Only then does
  `setup` create the mailbox and run the playbook in the window it opened.
- `--browser-profile` applies only to `--via browser`. With `--via api` it is refused before
  anything is created, and so are the API options with `--via browser`.
- **Part B.** `--provider outlook` without `--microsoft-account` is refused before anything is
  created, and `--microsoft-account` is refused with any other provider. With `--via api`,
  `--provider outlook` needs exactly one of `--graph-access-token-file` and `--graph-device-code`, and
  `--graph-client-id` is refused without `--graph-device-code`. The Graph options are refused
  with any other provider, as the Gmail options are with Outlook. `--provider yahoo --via api` is
  refused before anything is created, because Yahoo publishes no mail-settings API.
- **Part C.** `--provider fastmail --via api` and `--provider proton --via api` are refused before
  anything is created: Fastmail's API tokens reach no rules or Sieve scripts, and Proton publishes
  no settings API. `--provider proton` without `--proton-accept-e2ee-off` is refused before
  anything is created, and the flag is refused with any other provider. With the flag, the CLI prints
  the consequence on stderr before the window opens.
- `--mode auto` (pick a Tier-1 playbook, otherwise Tier 2) and `--mode agent-interactive` stay
  planned.

#### Step model

A playbook is an ordered list of **typed steps**. The runner (`PlaybookRunner`) executes them in
order and records each outcome in a transcript.

| Step kind           | What it does                                                                                                                                                                                                                                         |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Browser`           | Drives the provider's settings UI in the visible window: navigate, fill, select and click by `Locator`.                                                                                                                                              |
| `Api`               | Calls the provider's settings API (Gmail API, Microsoft Graph).                                                                                                                                                                                      |
| `AwaitConfirmation` | Waits on the `ForwardingSetupSession` for the provider's forwarding-confirmation mail, then confirms the destination (see [ForwardingSetupSession](#forwardingsetupsession-contract)).                                                               |
| `StepUp`            | Pauses for a human step-up challenge and resumes after it clears ([below](#pause-for-human-step-up-and-resume)). A playbook places explicit `StepUp` checkpoints where its provider is known to challenge; the runner also inserts one on detection. |
| `Verify`            | The scope and delivery verification step that ends every playbook ([below](#scope-and-delivery-verification-step)).                                                                                                                                  |

Rules every step follows:

1. **Idempotent.** Before a step changes anything, the runner reads the provider's current
   forwarding state (`ForwardingState`: forwarding addresses and their verification, global
   forwarding, and the filters that forward). A step whose effect is already present is recorded
   as `already-satisfied` and skipped. Re-running a playbook after a failure or a step-up
   therefore never adds a second address or a second filter.
2. **Least change.** A step changes only what the rule needs: it registers the inbound address,
   creates one sender-scoped filter, and turns global forwarding off only when it targets the
   inbound address. It never edits or deletes other filters or other forwarding addresses.
3. **Ordered for safety.** The address is registered and confirmed before the filter exists, and
   the filter is created last. Until the filter exists nothing is forwarded, so a playbook that
   stops early leaves no mail flowing to Agent Harbor.
4. **Reported.** Each change a step makes is recorded as an applied change
   (`forwarding-address-registered`, `forwarding-address-confirmed`,
   `global-forwarding-disabled`, `sender-filter-created`). A failed or cancelled run reports
   exactly the applied changes, and how to undo each one. Its pending confirmation login is
   always closed.

Sender domains come from the login sender profiles
([Sender profiles](#rest-api)), never from a hard-coded domain: `--sender-profile claude`
resolves to `mail.anthropic.com`. A profile the client does not know is refused.

#### Pause for human step-up and resume

Providers re-authenticate the owner before sensitive settings changes: Google's "Verify it's you"
(password, passkey, or a phone prompt), Microsoft's MFA prompt, Fastmail's sudo password, Yahoo's
account key, and Proton's password and 2FA confirmation. A playbook never answers these. It hands
the window to the operator:

1. **Detection.** Each provider declares `StepUpDetector`s. A detector matches the current page by
   URL (host and path prefix, for example `accounts.google.com` + `/v3/signin/challenge`, or
   `login.microsoftonline.com`) or by a page marker (a heading such as "Verify it's you"). The
   runner checks the detectors after every `Browser` action and at every explicit `StepUp`
   checkpoint. **Part A2:** a page marker matches the page's headings (elements with the
   `heading` role) only, not the whole page text, because the production backend reports only the
   URL and the headings of the current page (see
   [What the backend never reads](#what-the-backend-never-reads)). The provider's **sign-in**
   pages are detectors too (kind `sign-in`; for Google, `accounts.google.com` with the path
   prefixes `/v3/signin/identifier`, `/ServiceLogin` and `/AccountChooser`, to be confirmed by
   the live verification). A throw-away profile therefore starts with a `sign-in` step-up, in
   which the operator signs in to the web-mail in the window.
2. **Prompt.** On detection, the runner records a `StepUp` step and calls the
   `OperatorPrompter` with a `StepUpPrompt`: the provider, the challenge kind (`password`,
   `passkey`, `device-prompt`, `emailed-code`, `sign-in` (part A2), `unknown`), and plain
   instructions ("Google is
   asking you to confirm it's you in the browser window. Complete the prompt there; setup
   continues by itself."). The prompt never contains a secret, and Agent Harbor never reads or
   types the factor. **Part A2:** before it prompts, the runner asks the backend to bring the
   setup window to the front (`SetupBrowser::bring_to_front`).
3. **Wait.** The runner polls the page every second until no detector matches. It stops waiting
   when the step-up timeout elapses (`step-up-timed-out`) or when the operator cancels
   (`cancelled`, Ctrl-C in the CLI).
4. **Resume.** After the challenge clears, the runner reads the forwarding state again and
   re-runs **the step that was interrupted** from its start. Because steps are idempotent, a
   change the provider applied before it challenged is detected as `already-satisfied`, and one it
   did not apply is made now. One step may be interrupted at most three times; the fourth
   detection fails the run (`step-up-loop`).
5. **Failure.** A timed-out or cancelled step-up ends the run as in rule 4 of the step model: the
   pending confirmation login is closed, and the report lists the applied changes.

#### Visible-window requirement

Setup must run where the operator can see it and complete step-up prompts: the operator's own
browser profile (`WindowMode::OperatorBrowser`) or a visible managed window
(`WindowMode::VisibleManaged`). A hidden or headless window (`WindowMode::Hidden`) is allowed only
in hermetic tests against the mock web-mail UIs. The code enforces this in two places, so that
choosing hidden mode for a real provider is impossible rather than discouraged:

- **Target typing.** A playbook runs against a `PlaybookTarget`. `PlaybookTarget::production` has
  the provider's fixed origins. `PlaybookTarget::hermetic` can be built only from a loopback URL
  (`127.0.0.0/8`, `::1`, `localhost`). Before any step, the runner refuses a `Hidden` window
  with a production target (`hidden-window-refused`).
- **Browser typing.** The only `Hidden` browser is the hermetic test browser (feature
  `test-support`). It refuses to load any non-loopback URL.

The CLI offers no option to hide the window.

**Part A2** adds a third check, **evidence**: for a production target, the runner also asks the
browser to prove that its window is visible (`SetupBrowser::verify_visible`, below) and refuses to
start when it cannot (`window-not-visible`). A browser that only _claims_
`WindowMode::VisibleManaged` is not enough.

#### Visible-window browser backend

> **Status:** ✓ Implemented (M23 part A2, 2026-10-20); tested against the hermetic mocks, not yet
> against a real provider (M23 interactive live verification).

The production `SetupBrowser` is **`ElectronSetupBrowser`** in `ah-cli`
(`crates/ah-cli/src/credentials/setup_browser.rs`). It is built from what already drives real
browsers for Agent Harbor, and adds no new browser stack:

- the **Electron automation host** (`electron-app/src/main/automation-rpc.ts`), spawned by
  `ElectronRpcClient` (`crates/ah-cli/src/cloud_coding.rs`), which already hosts Playwright for
  `ah ask`, `ah browser` and the login drivers;
- its **real-Chromium engine**: `launchRealChromium` starts a Chromium-family browser with
  Playwright's `launchPersistentContext`, strips `--enable-automation`, and applies the stealth
  init script. `ah ask --browser` (`crates/ah-cli/src/browser_engine.rs`) uses the same engine;
- the browser lookup of `ah browser-profiles login` (`find_chromium_binary`, which prefers Google
  Chrome), the managed-profile layout (`browsers/chromium` under an Agent Browser Profile;
  `managed_chromium_user_data_dir`), and the profile lock of `ah browser` (`.ah-browser.lock`).

**Decision: a visible managed window, not the operator's everyday browser profile.** The backend
reports `WindowMode::VisibleManaged`. `WindowMode::OperatorBrowser`, driving the Chrome profile
the operator uses every day, stays reserved and is not implemented. The reasons:

1. Since Chrome 136, Chrome ignores `--remote-debugging-port` and `--remote-debugging-pipe` for
   its default user-data directory
   (<https://developer.chrome.com/blog/remote-debugging-port>). The everyday profile cannot be
   automated over CDP at all.
2. Working around that by copying the everyday profile into another user-data directory copies
   its cookies. That is cookie export, which this design never does.
3. Attaching to the operator's running browser over a remote-debugging **port** would let any
   local process that reaches the port drive every signed-in site of that profile, not only the
   web-mail. A copy of the profile has the same problem.
4. A profile in use by the operator's running browser is locked. A second browser process cannot
   open it.

Driving the operator's own browser would need a browser extension, which belongs with Tier 2.

**Decision: why Electron's own window is not used.** Google refuses sign-in in the embedded
Electron browser (this is why `ah desktop login-session` opens Gemini in a real Chromium). The
backend therefore always uses the real-Chromium engine, never an Electron `BrowserWindow`.

##### Profile

| `--browser-profile` | User-data directory                                                                                                                                  | Session after the run                                                           |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------- |
| omitted (default)   | A new throw-away directory: `$XDG_RUNTIME_DIR/agent-harbor/forwarding-setup/<random>` on Linux, a private temporary directory elsewhere, mode `0700` | Deleted with the directory when the window closes                               |
| `<NAME>`            | The managed `browsers/chromium` directory of the existing Agent Browser Profile `<NAME>`                                                             | Kept in the profile, which the operator signed in to earlier or signs in to now |

- The default is the least-privilege choice: no web-mail session outlives the run. The operator
  signs in to the web-mail in the window, as the run's first step-up (`sign-in`). Setup is rare
  (once per account, and again after a rotation), so signing in each time costs little.
- `--browser-profile` never creates a profile. A missing profile is refused before anything is
  created, with the hint `ah browser-profiles create <NAME>`. The backend holds the profile's
  `.ah-browser.lock` for the whole run, so a profile in use by `ah browser` is refused, and
  `ah browser` cannot open the profile during setup.
- With `--browser-profile`, `setup` warns once on stderr that a web-mail session stored in an
  Agent Browser Profile is sealed into the vault by `ah credentials push` and synchronized to the
  operator's other devices, and that any agent allowed to run `ah browser --profile <NAME>` can
  read the mailbox.
- ☐ When the run ends, `setup` also writes a
  [site mode](Agent-Browsers/Agent-Browser-Profiles.md#site-modes) into the profile for
  the web-mail host: `operator-only`, with the source `email-forwarding-setup`. From then on
  no agent that drives the profile can open that host, unless the operator's own entry
  allows it. Engines that can't enforce site modes then refuse the profile. The person's
  own use of the profile is unchanged. An entry that the operator wrote for that host is kept. A later run of `setup` on the same profile, started from
  the operator's terminal (`setup` refuses to start inside an agent's task), treats its own
  entry (the one with this source) as `agent`, in memory, for the setup window it opens
  (`setupBrowserOpen`) only; no other window or process on the profile gains it. Once this is built, the warning above says so instead of
  naming the agents. _Design choice, 2026-12-27._
- The backend never imports cookies into either kind of profile. In particular it does not run
  the cookie priming that `launchRealChromium` performs for `ah ask`.

##### Launch and transport

- The CLI spawns one Electron automation host for the run and calls new JSON-RPC methods on it
  (below). The host launches one browser with `launchPersistentContext(userDataDir, { headless:
false, ... })`. `headless: false` is a constant in the host. The request has no `headless`,
  `offscreen` or browser-arguments field, and the host rejects a request that carries one
  (`InvalidParams`).
- **No debugging port.** Playwright controls the browser it launches over
  `--remote-debugging-pipe`, a pair of inherited file descriptors that no other process can
  open. The host refuses to launch when the arguments would contain `--remote-debugging-port`.
  (The automation host's own Electron process keeps its loopback debugging port, which exposes
  only the host's own windows. The setup browser is a separate process.)
- The browser runs on the operator's display. On Linux the backend requires `WAYLAND_DISPLAY` or
  `DISPLAY` in the CLI's environment, and never starts the nested compositor that
  `DisplaySession::ensure` starts on a headless host: a window on a display nobody watches is a
  hidden window (`no-visible-display`). A hermetic target may use any display, including the
  nested compositor and Xvfb ([Testing the browser backend](#testing-the-browser-backend)).
  Showing the window over the noVNC remote view of an interactive login surface
  ([Login-Surface-Lifecycle.md](Login-Surface-Lifecycle.md)) is not part of A2.
- If the automation host's stdin closes (the CLI exited or was killed), the host closes the
  browser. A setup window therefore never outlives the command that drives it.

##### Visibility evidence

After the browser has opened its first page, and before the runner starts, the backend collects
`VisibilityEvidence` and the runner refuses a production run unless all of it holds:

1. the browser was launched headed (the host constant above);
2. the window state, read with CDP `Browser.getWindowForTarget`
   (<https://chromedevtools.github.io/devtools-protocol/tot/Browser/#method-getWindowForTarget>),
   is `normal`, `maximized` or `fullscreen`, never `minimized`, and the window is at least
   400 × 300 pixels;
3. after `page.bringToFront()`, the page reports `document.visibilityState === "visible"`
   (<https://html.spec.whatwg.org/multipage/interaction.html#page-visibility>). The setup page
   does not get the Page Visibility override that the stealth init script applies for `ah ask`;
   with that override the check would always pass.

If a check fails, the backend restores the window once (`Browser.setWindowBounds` with
`windowState: "normal"`) and checks again. If it still fails, setup stops with
`window-not-visible` before anything is created. The evidence is part of the report
(`"window": {"mode": "visible-managed", "verified": true}` in the JSON).

These three checks do not catch a normal-sized window placed outside every screen, or a browser
that a wrapper script launched headless despite the host constant. Part B adds a check for each
([Visible-window hardening](#visible-window-hardening-part-b)).

##### Lifecycle

- **One window for the whole run.** The window opens before the login mailbox exists and stays
  open across every step, including step-up pauses. Before each step-up prompt the backend brings
  it to the front.
- **The operator closes the window.** The host reports it (`setupBrowserClosed`), and the next
  browser call fails with `BrowserError::WindowClosed`. The run ends like a cancellation: the
  confirmation login is closed and the report lists the applied changes.
- **Success.** The backend closes the browser, deletes a throw-away profile directory, and
  `setup` prints that it closed the setup window.
- **Failure.** When stdin is a terminal, the window stays open so the operator can look at the
  settings and undo the changes the report lists. `setup` prints "The setup window stays open;
  close it or press Enter to finish" and waits for the window to close, Enter, Ctrl-C, or the
  step-up timeout, whichever comes first. Without a terminal, the backend closes the window at
  once. Either way the throw-away directory is deleted after the window closes. A directory that
  cannot be deleted is reported by path, as a warning.

##### Navigation and the active page

- `goto` loads only URLs on the target's **settings origins**: for Gmail,
  `https://mail.google.com`; for a hermetic target, the mock's loopback origin. Any other URL is
  refused (`BrowserError::Refused`) before the browser sees it.
- A popup that a settings page opens on a settings origin, or on the provider's settings-dialog
  origin (Gmail: `https://mail-settings.google.com`), becomes the **active page**: actions and
  queries go to the newest such popup until it closes or the next `goto`, which closes popups the
  run opened and returns to the main tab.
- The operator may navigate anywhere in the window during a step-up. The backend reads such a
  page's URL and headings for step-up detection, and nothing else.

##### What the backend never reads

- **No cookies or storage.** The RPC surface of a setup session has no method that returns
  cookies, `localStorage`, `sessionStorage`, IndexedDB or a Playwright `storageState`. The host
  never calls `context.cookies()` or `storageState()` for a setup session, and never evaluates
  `document.cookie`.
- **No page dumps.** No screenshots, no outer HTML, no network capture (HAR or bodies), no
  console capture. `snapshot` returns the URL and the page's headings, and nothing more.
- **Scoped queries.** `query` returns, for the elements one locator matches on the active page:
  the role, the accessible name, the text (at most 2 KiB per element), the value of form controls,
  the checked and disabled states, and a select's options (value, label, selected). It answers only
  on a settings origin. A playbook queries the settings regions it needs, never a mail view.
- **No arbitrary scripts.** A setup session cannot run `sessionEvalScript` or any other
  caller-supplied script. The host keeps setup sessions in their own table, which the other
  methods do not see.
- **No secrets in logs.** The inbound address that `fill` and `select` send is a secret. The
  Rust client logs a setup call's method and id only, never its parameters (the existing
  `send_rpc_request` trace of the full request is bypassed for setup calls). The host does not
  log setup parameters. `ElementInfo`'s `Debug` prints sizes, not text.

##### Automation-host RPC

| Method                              | Parameters                                                                                                                                                                                                                                                                                                              | Result                                                    |
| ----------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------- |
| `setupBrowserOpen`                  | `executablePath`, `userDataDir`, `settingsOrigins`, `dialogOrigins`, `startUrl` (on a settings origin)                                                                                                                                                                                                                  | `sessionId`, `evidence`                                   |
| `setupBrowserAct`                   | `sessionId`, `action` (`goto`, `fill`, `check`, `select`, `click`, `press`, `waitFor`, `query`, `snapshot`, `bringToFront`, `verifyVisible`, and the hermetic-only `placeWindow` of part B), and the action's `url`, `locator`, `value`, `key` (`press`: `Enter` only, part B), `bounds` (`placeWindow`) or `timeoutMs` | The action's result (a snapshot, element infos, evidence) |
| `setupBrowserClose`                 | `sessionId`                                                                                                                                                                                                                                                                                                             | `{}`                                                      |
| `setupBrowserClosed` (notification) | `sessionId`, `reason`                                                                                                                                                                                                                                                                                                   | —                                                         |

A locator travels as JSON (`{"role": "button", "name": "Next", "within": {...}}` or
`{"label": "From"}`). The host maps it to Playwright's `getByRole(role, { name, exact: true })`
and `getByLabel(label, { exact: true })`
(<https://playwright.dev/docs/locators>), scoped by `within`. Actions need exactly one match
(Playwright's strict mode): none is `BrowserError::NotFound`, several are
`BrowserError::Ambiguous`. After `click` (and `press`), the host waits for the page to settle (a navigation to
finish, or 500 ms without DOM mutations, at most `timeoutMs`), and returns the snapshot.

##### Library changes (`ah_credentials::forwarding_setup`)

- `SetupBrowser` gains `wait_for(&Locator, Duration) -> bool`, `query(&Locator) ->
Vec<ElementInfo>`, `bring_to_front()` and `verify_visible() -> VisibilityEvidence`.
  `PageSnapshot` becomes `{ url, headings }`, so no playbook can depend on a page's full markup.
  `FormBrowser` keeps the markup internally and answers the same calls from it.
- `Locator` gains role-and-name, label and `within` forms, which the CSS form keeps alongside
  for the hermetic mocks only. `html.rs` resolves them for `FormBrowser` with a documented
  subset of the accessible-name computation (<https://www.w3.org/TR/accname-1.2/>): `aria-label`,
  `aria-labelledby`, `<label for>` and wrapping labels, a button's `value`, and text content. The
  real-backend hermetic test runs the same locators through Playwright against the same mock, so
  a gap between the two implementations fails a test.
- `enforce_window_policy` takes the evidence as well. `PlaybookError` gains `WindowNotVisible`
  (`window-not-visible`) and `NoVisibleDisplay` (`no-visible-display`), and `BrowserError` gains
  `WindowClosed` and `Ambiguous`.

#### Reading the settings pages

> **Status:** ✓ Implemented (M23 part A2, 2026-10-20). Replaced the mock-only `data-*` reads of
> part A. The labels are confirmed against Gmail's real pages by the M23 live verification.

The Gmail playbook reads the forwarding state from what Gmail shows a person: the accessible
roles, names and text of the settings pages. It does not use Gmail's element ids, class names or
generated attributes, which change without notice. Every locator lives in one table
(`GmailUiLocators`), so a change in Gmail's pages is fixed in one place.

The labels below follow Gmail's settings pages as documented by Google
(<https://support.google.com/mail/answer/10957>) and as commonly shown. The M23 interactive live
verification confirms each of them against the real pages and corrects the table.

| State or action              | How the playbook finds it                                                                                                                                                                                                                         |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Settings loaded              | `goto` the settings URL, then `wait_for` the button "Add a forwarding address" (Forwarding and POP/IMAP) or the link "Create a new filter" (Filters and Blocked Addresses)                                                                        |
| Confirmed forwarding address | The options of the combobox next to the radio button "Forward a copy of incoming mail to", where Gmail offers confirmed addresses only (to be confirmed by the live verification)                                                                 |
| Pending forwarding address   | Text in the Forwarding region that contains the address together with a "Verify" button or a "Re-send email" control                                                                                                                              |
| Global forwarding            | The checked state of the radio buttons "Disable forwarding" and "Forward a copy of incoming mail to"; when the second is checked, the combobox's selected option is the target                                                                    |
| Filters                      | Each row of the filter list: its text after "Matches:" is the criteria, and its text after "Do this:" is the actions; "Forward to <address>" is the forwarding action. The sender criterion is the `from:` term, with Gmail's parentheses removed |
| Add an address               | Button "Add a forwarding address", textbox in the dialog, button "Next"; Gmail asks to confirm in a popup (button "Proceed"; its origin, assumed `mail-settings.google.com`, is confirmed live), then shows a notice (button "OK")                |
| Create a filter              | Link "Create a new filter", textbox "From", "Create filter", checkbox "Forward it to", the combobox beside it, "Create filter"                                                                                                                    |

**Fail closed.** The state read feeds the scope gate, and a gate that misses a filter could pass
an unscoped rule. So the reader refuses (`unexpected-page`) instead of guessing whenever:

- a filter row mentions the inbound address but does not parse as "Matches: … Do this: …", or
  parses but does not name it as its "Forward to" destination;
- the Forwarding region mentions the inbound address but it is neither an option of the
  combobox nor a pending address;
- "Forward a copy of incoming mail to" is checked but its destination cannot be read;
- the region it reads is missing, or a locator that must match once matches several elements.

A row that does not mention the inbound address is still read when it parses, so the report can
note other forwarding. When it does not parse, it is ignored.

**The mock renders the same page structure.** The hermetic Gmail mock
(`crates/ah-cred-test-server/src/webmail/mod.rs`) renders the settings pages with Gmail's visible
labels: `<label>` elements, `<input type="button" value="…">` controls, the "Matches:" and "Do
this:" filter rows, a combobox of confirmed addresses, a pending-address block with "Verify" and
"Re-send email", the confirmation popup (a form with a `target`, which a real browser opens as a
new window and `FormBrowser` follows in place), and a sign-in page for a session that is not
signed in. It renders **no** `data-forwarding-*`, `data-verification` or `data-filter-*`
attributes, and a test asserts that, so no reader can depend on markup only the mock has.

#### Testing the browser backend

> **Status:** ✓ Implemented (M23 part A2, 2026-10-20); tested against the hermetic mocks, not yet
> against a real provider (M23 interactive live verification).

- **Hermetic and headed.** The real-backend tests run `ElectronSetupBrowser` against the Gmail
  mock with a `PlaybookTarget::hermetic` target. The browser is headed on whatever display the
  test runner provides: Xvfb under the `just test-*` recipes (`scripts/xvfb-run-test.sh`), or the
  nested compositor on a host with no display. No real account, no network beyond loopback, and
  no `--headless` anywhere: the hermetic tests exercise the same launch path as production.
- **The human is simulated at the mock.** Where a person would complete a step-up, the test
  completes the mock's challenge over HTTP while the runner polls. This stand-in is justified in
  the test's header, as the test-writing rules require.
- **The confirmation mail is real.** As in the part A end-to-end test, the mock sends the
  forwarding-confirmation mail through the signed inbound message API of an in-process
  `ah-rest-server` (SQLite), so `ForwardingSetupSession` takes it through DKIM verification and
  purpose dispatch.
- **When the browser stack is missing.** A test that needs the Electron host or a
  Chromium-family browser and cannot find it reports a skip through the skip tracker
  (`scripts/collect-skipped-tests.sh`). It never passes silently.
- **The `FormBrowser` tests stay.** They cover the playbook logic in milliseconds and without a
  browser. The real-backend test proves that the same locators work in a real browser.

#### JSON output

> **Status:** ✓ Implemented (M23 part A2, 2026-10-20). Part A printed two JSON documents (the
> address, then the playbook report), which a JSON parser reading stdout rejects.

`setup --mode playbook --json` prints **exactly one** JSON document on stdout, success or failure:

```json
{
  "action": "set up",
  "account": "<account>",
  "slug": "<slug>",
  "address": "<inbound address>",
  "registeredAt": "<RFC 3339>",
  "playbook": {
    "action": "playbook",
    "provider": "gmail",
    "window": { "mode": "visible-managed", "verified": true },
    "applied": [
      "forwarding-address-registered",
      "forwarding-address-confirmed",
      "sender-filter-created"
    ],
    "steps": [{ "step": "register-forwarding-address", "kind": "browser", "outcome": "done" }],
    "scope": { "scopedFilters": 1, "globalForwardingElsewhere": false, "deliveryProbed": false }
  }
}
```

- On failure `playbook` is `{"action": "playbook-failed", "provider", "error", "message",
"applied"}`, the document is still printed once, and `setup` exits non-zero. `window` is
  omitted for `--via api`.
- **Part B.** `scope` gains `globalForwardingChecked` (`false` on the Outlook API path, which
  cannot read mailbox forwarding). Both forms gain `notes` (strings for the operator: the
  Microsoft 365 tenant-policy note, a forward rule left unchanged, mailbox forwarding left
  unread). A failure gains `fallbacks` (`["manual-relay", "change-login-address", "imap-read"]`
  for `sender-scoped-forwarding-unavailable` and a failed delivery probe, `[]` otherwise) and,
  for `sender-scoped-forwarding-unavailable`, `reason` (`no-per-sender-forward`,
  `verification-enables-forward-all`, `forward-path-unconfirmed` or, part C,
  `forwarding-needs-paid-plan`). The error message on stderr lists each fallback with the command
  or setting it needs.
- A refusal before the mailbox exists prints no JSON document; the error goes to stderr, as for
  every refusal today.
- Progress lines, step-up prompts and the stay-open notice go to stderr, so stdout holds the one
  document.
- `--mode manual --json` is unchanged (one document without `playbook`).

#### Part A2 implementation notes

> **Status:** ✓ Implemented (M23 part A2, 2026-10-20).

Where the implementation settles details the sections above leave open:

- **Code.** `crates/ah-cli/src/credentials/setup_browser.rs` (`ElectronSetupBrowser`),
  `electron-app/src/main/setup-browser.ts` (the host's setup sessions) and
  `electron-app/src/main/real-chromium.ts` (the real-Chromium launcher and stealth script shared
  with `ah ask --browser`), `crates/ah-cli/src/browser_profile_lock.rs` (the `.ah-browser.lock`
  shared with `ah browser`), and `crates/ah-credentials/src/forwarding_setup/dom.rs` (the
  `FormBrowser`'s role and label resolution).
- **Preflight order.** `setup` runs `plan_playbook` (options only), resolves the account and the
  server, then opens the window: display, Chromium-family browser, automation host, profile and its
  lock, window, evidence. Only then is the mailbox created.
- **The automation host's own state.** The host process is started with a private
  `--user-data-dir` (the `host` directory beside the throw-away `browser` directory under
  `$XDG_RUNTIME_DIR/agent-harbor/forwarding-setup/<random>/`, or a temporary directory with
  `--browser-profile`) instead of `--profile-path`, so it never shares a directory with the setup
  browser. `--browser-profile` creates the profile's `browsers/chromium` directory when the profile
  exists without one; it never creates the profile.
- **Agent Harbor's nested compositor** is recognized by `AH_NESTED_WAYLAND_DISPLAY`, which every
  child of a session on that compositor inherits, by weston's `ah-<pid>-<n>-wl` socket name, and
  by a socket inside an `ah desktop` session's private `ah-desktop-*` runtime directory (its
  headless sway). These identify Agent Harbor's own compositors only: a process that deliberately
  scrubs them can still point setup at a display nobody watches, and so can any invisible X server
  (Xvfb) the operator's environment names in `DISPLAY`.
- **Errors.** A closed window ends the run with `PlaybookError::WindowClosed` (code
  `window-closed`); the confirmation login is closed and the report lists the applied changes.
  `window-not-visible` and `no-visible-display` carry the reason.
- **Settle after a click.** The host waits 500 ms for a navigation or a popup to start, then for
  the active page's `DOMContentLoaded` (bounded by the action's timeout), rather than for a period
  without DOM mutations.
- **Locator roles.** Besides the roles listed above, locators may name `option`, `dialog`, `row`,
  `cell`, `listitem` and `group`; the Gmail reader reads the Forwarding and Filters regions row by
  row.
- **Text.** The real backend reports an element's rendered text (`innerText`), which keeps table
  cells apart; `FormBrowser` separates elements with spaces to match. A text the reader must see
  whole and that was truncated at 2 KiB is refused (`unexpected-page`).
- **Pending addresses.** A pending address is a row of the Forwarding region that names it next
  to "Re-send email". The playbook clicks "Re-send email" only when the region has exactly one.
- **Not implemented, for the live verification:** if Google refuses sign-in in the
  Playwright-launched Chrome, sign in first in a plain browser launch on the same profile
  (`--browser-profile`), then run setup on that profile.

#### ForwardingSetupSession contract

`ForwardingSetupSession` is the setup-time consumer of the login mailbox
([Production Login-Mailbox Entry Point](#production-login-mailbox-entry-point)):

- It opens a pending login on the account's mailbox through `LoginMailChannel`, with the
  provider's **forwarding-confirmation sender profile** (`google-forwarding-confirmation` for
  Gmail and Workspace, `yahoo-forwarding-confirmation` for Yahoo Mail (part B),
  `proton-forwarding-confirmation` for Proton Mail (part C); Outlook and Fastmail need none,
  because their rules need no destination confirmation). It refuses every other profile, so it
  can never take a login magic-link.
- It opens **before** the step that makes the provider send the confirmation mail. Mail that
  arrives before then is dropped as unsolicited.
- It takes the confirmation through the existing take path (DKIM and DMARC verified, correlated,
  single use), and returns a `ForwardingConfirmation` (a link, a code or both; `Debug` redacts
  both).
- It accepts a confirmation link only on the provider's confirmation origins (Gmail:
  `https://mail-settings.google.com` and `https://mail.google.com`; for a hermetic target, the
  mock's loopback origin). A link elsewhere is refused (`untrusted-confirmation-link`) and never
  opened.
- **Confirming the destination needs no account session.** The confirmation proves control of
  the inbound address, which Agent Harbor owns; it does not act on the mail account. The
  `ConfirmationFollower` therefore opens the link over HTTP without cookies and submits the
  provider's confirmation form. No browser window is involved. A provider that confirms by code
  in its settings UI gets the code typed by a `Browser` step instead.
- It closes its pending login when the run ends without consuming it.

#### Scope and delivery verification step

The `Verify` step reads the forwarding state one last time and passes only when all of these
hold:

1. The inbound address is a **confirmed** forwarding address.
2. Global forwarding does **not** target the inbound address.
3. At least one filter forwards to the inbound address, and **every** filter that forwards to it is
   sender-scoped: its sender criterion lists only domains of the requested sender profiles
   (exact domain, `@domain` or `*@domain`; an `OR` or `{…}` list is accepted only if every member
   is such a domain). A filter that forwards to the inbound address without a sender criterion,
   or with a sender outside the profiles, fails the gate (`filter-not-sender-scoped`). Extra
   criteria, such as a subject, only narrow a filter and are accepted.
4. When a delivery probe is supplied, a probe message from the profile's sender reaches the
   login mailbox within its window. The hermetic tests supply one. The production probe (a
   harmless Claude login-code request) belongs to the interactive live verification of M23.

**Part B: providers without registered forwarding addresses.** Outlook rules forward to any
address without registering or confirming it. Each provider therefore declares a
`ForwardingModel`: `RegisteredAddress` (Gmail, Google Workspace, Yahoo Mail, Proton Mail), for
which rule 1 applies as written, or `RuleOnly` (Outlook / Microsoft 365, and Fastmail since part
C), for which
rule 1 becomes "at least one **enabled** rule sends to the inbound address in a way that keeps the
original message" (for Outlook, a redirect; see
[Outlook / Microsoft 365 playbook](#outlook--microsoft-365-playbook-part-b)). Rule 3 counts every
rule that sends to the inbound address, enabled or not, because a disabled unscoped rule can be
turned on later. A provider whose mailbox-wide forwarding cannot be read on the chosen path
reports rule 2 as unchecked (`"globalForwardingChecked": false` in the JSON) instead of passing it
silently; the Outlook API path and the Fastmail playbook (part C) do this, and their sections say
why that is acceptable.

**Decision: forward-all to another address.** Global forwarding to an address that is **not** the
inbound address is the operator's own configuration. It forwards nothing to Agent Harbor, so the
playbook does not change it and the gate passes. The report notes it. Global forwarding to the
inbound address is the least-privilege violation the gate exists for: the playbook turns it off,
and the gate fails if it is still on.

A failed gate is reported with the violations. The playbook does not delete what it created,
because a human must decide whether an existing filter is theirs. The failed gate means the
account's email channel is not marked `Verified`.

#### Provider playbooks

| Provider                    | Confirmation profile                                   | Playbook (part)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| --------------------------- | ------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Consumer Gmail**          | `google-forwarding-confirmation`                       | (A, implemented; part A2 drives it in the visible window and reads the state as in [Reading the settings pages](#reading-the-settings-pages).) **UI:** `#settings/fwdandpop`: "Add a forwarding address", enter the inbound address, "Next", "Proceed"; `AwaitConfirmation`; reload until the address shows as confirmed; leave "Disable forwarding" selected; `#settings/filters`: "Create a new filter", From = the profile domains, "Create filter", "Forward it to" the inbound address, "Create filter"; `Verify`. **API** (`--via api`): the operator adds the address in Gmail's settings, because consumer clients cannot call `forwardingAddresses.create`; the playbook waits for it to appear (`forwardingAddresses.get`), confirms it, creates the filter with `users.settings.filters.create` (`gmail.settings.basic`), and verifies with `forwardingAddresses.list`, `autoForwarding.get` and `filters.list`. |
| **Google Workspace**        | `google-forwarding-confirmation`                       | (A, implemented.) **API with domain-wide delegation:** a service-account JWT (RFC 7523) for `--workspace-user` with `gmail.settings.basic` and `gmail.settings.sharing`; `forwardingAddresses.create` (pending when Google requires confirmation; otherwise already accepted); `AwaitConfirmation` when pending; `filters.create`; `autoForwarding.update` to disable it only when it targets the inbound address; `Verify`. **Without delegation:** the Consumer Gmail UI playbook, unchanged.                                                                                                                                                                                                                                                                                                                                                                                                                             |
| **Outlook / Microsoft 365** | none (rules need no confirmation)                      | (B, specified.) **UI** (default): Outlook on the web, Settings → Mail → Rules: "Add new rule", condition "Sender address includes" `@<domain>` for each profile domain, action "Redirect to" the inbound address, "Save". **API** (`--via api`): Microsoft Graph `POST /me/mailFolders/inbox/messageRules` with `conditions.senderContains` and `actions.redirectTo` (`MailboxSettings.ReadWrite`). Steps, locators, step-up detectors, the scope rules and Microsoft 365 tenant policies are in [Outlook / Microsoft 365 playbook](#outlook--microsoft-365-playbook-part-b).                                                                                                                                                                                                                                                                                                                                               |
| **Yahoo Mail**              | `yahoo-forwarding-confirmation` (part B, provisional)  | (B, specified.) **UI only.** Yahoo's documented forwarding forwards **all** mail and is never turned on. The playbook reads the filter editor and configures a per-sender forward only when the editor offers one whose destination can be verified without turning on mailbox-wide forwarding; otherwise it stops with `sender-scoped-forwarding-unavailable` and offers the fallbacks below. See [Yahoo Mail playbook](#yahoo-mail-playbook-part-b).                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| **Fastmail**                | none (rules need no confirmation)                      | (C, implemented.) **UI only:** Fastmail's API tokens reach no rules or Sieve scripts (the part A sketch's JMAP `SieveScript/set` is not offered). Settings → Filters & Rules: per profile domain, "Create rule", condition "From" "contains" `@<domain>`, action "Send a copy to" the login address (the original message), "Save"; `RuleOnly` gate. See [Fastmail playbook](#fastmail-playbook-part-c).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| **Proton Mail**             | `proton-forwarding-confirmation` (part C, provisional) | (C, implemented.) **UI only** (no settings API; Proton's Sieve has no `redirect`, and Bridge configures nothing). Settings → Forward and auto-reply → Forward emails: "Add forwarding rule" to the login address with conditions "the sender contains `@<domain>`" (match any), "Send confirmation email"; the invitation is accepted through `ForwardingSetupSession`. Paid plans only; the operator accepts that Proton turns off end-to-end encryption for the forwarded address (`--proton-accept-e2ee-off`). See [Proton Mail playbook](#proton-mail-playbook-part-c).                                                                                                                                                                                                                                                                                                                                                 |

**Fallbacks when sender-scoped forwarding is impossible** (Yahoo without a forward action on its
filters, a Microsoft 365 tenant that blocks external forwarding, a Proton Mail account on a free
plan, or any other provider that cannot scope by sender):

1. **Manual relay** (least privilege, not unattended): at login time the operator runs
   `ah credentials email-forwarding receive <ACCOUNT> --profile claude --reveal` after forwarding
   the single login mail by hand, or reads the code and enters it at the `LoginRequest` prompt.
2. **Change the login address** of the LLM account to an address on a provider that can scope
   forwarding, for example a Gmail or Fastmail address, or a domain address with Cloudflare Email
   Routing rules.
3. **Opt-in IMAP read** (`ImapEmailSource`, with a Yahoo app password): explicit and
   non-default. It warns that it grants whole-mailbox read access.

Mailbox-wide forwarding to the inbound address is never offered as a fallback.

**How a refusal offers the fallbacks (part B).** A playbook that stops with
`sender-scoped-forwarding-unavailable` or `delivery-probe-failed` lists the fallbacks above in
its report (`"fallbacks": ["manual-relay", "change-login-address", "imap-read"]` in the JSON),
each with the command or setting it needs. It runs none of them: each has a cost that the operator
chooses.

#### Outlook / Microsoft 365 playbook (part B)

> **Status:** ◐ Implemented 2026-10-20 (M23 part B) and tested against the hermetic Outlook-like
> mock and mock Graph (`crates/ah-credentials/src/forwarding_setup/outlook.rs` and
> `graph_api.rs`); not run against a real account. The Outlook on the web labels and the Microsoft
> sign-in URLs below come from Microsoft's documentation and are confirmed or corrected by the M23
> interactive live verification, as the Gmail labels are; where the implementation had to choose
> a label the documentation does not give, [Part B implementation
> notes](#part-b-implementation-notes) says so.

One playbook serves Outlook.com personal accounts and Microsoft 365 work or school accounts.
`--microsoft-account <personal|work>` says which, because the start page, the token endpoint and
the tenant-policy hints differ, and the playbook does not guess.

**What Microsoft supports** (researched 2026-10-20):

| Fact                                                                                                                                                                                                                                                                                                                                                                                                                         | Source                                                                                                                                                                                                        | Confidence                                                               |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------ |
| Graph creates an inbox rule with `POST /me/mailFolders/inbox/messageRules`; the least privileged permission is `MailboxSettings.ReadWrite`, delegated for work or school **and** personal accounts                                                                                                                                                                                                                           | <https://learn.microsoft.com/en-us/graph/api/mailfolder-post-messagerules?view=graph-rest-1.0>                                                                                                                | Confirmed (documentation)                                                |
| A rule's sender conditions are `senderContains` (strings that appear in the message's `from`) and `fromAddresses` (exact addresses); collections are matched as "any of", and different conditions must all hold                                                                                                                                                                                                             | <https://learn.microsoft.com/en-us/graph/api/resources/messagerulepredicates?view=graph-rest-1.0>                                                                                                             | Documented; the AND/OR semantics are confirmed by the hermetic mock only |
| Its forwarding actions are `forwardTo`, `forwardAsAttachmentTo` and `redirectTo`                                                                                                                                                                                                                                                                                                                                             | <https://learn.microsoft.com/en-us/graph/api/resources/messageruleactions?view=graph-rest-1.0>                                                                                                                | Confirmed (documentation)                                                |
| Graph returns `senderContains` values upper-cased (`"adele"` comes back as `"ADELE"`)                                                                                                                                                                                                                                                                                                                                        | The example response on the create-rule page above                                                                                                                                                            | Documented example; the reader compares case-insensitively               |
| A **forwarded** message appears to come from the mailbox owner; a **redirected** one keeps the original sender                                                                                                                                                                                                                                                                                                               | <https://support.microsoft.com/office/45aa9664-4911-4f96-9663-ece42816d746>                                                                                                                                   | Confirmed (documentation)                                                |
| Exchange Online rewrites the envelope sender of redirected mail (SRS), which fixes SPF but not DMARC; DMARC then rests on the original DKIM signature surviving                                                                                                                                                                                                                                                              | <https://learn.microsoft.com/en-us/exchange/reference/sender-rewriting-scheme>                                                                                                                                | Confirmed (documentation)                                                |
| Whether a mailbox-rule redirect keeps the original DKIM signature valid                                                                                                                                                                                                                                                                                                                                                      | An archived Microsoft blog says mailbox-rule redirects could break it (<https://learn.microsoft.com/da-dk/archive/blogs/tzink/an-update-on-the-forwarding-email-problem-in-office-365>); no current statement | **Uncertain**: the live verification and the delivery probe decide       |
| Outlook on the web: Settings → Mail → Rules → "Add new rule"; actions include "Forward to", "Forward as attachment" and "Redirect to"; "Stop processing more rules"; "Save". Outlook.com uses the same steps                                                                                                                                                                                                                 | <https://support.microsoft.com/office/45aa9664-4911-4f96-9663-ece42816d746>                                                                                                                                   | Documented; exact labels confirmed live                                  |
| Outlook.com mailbox forwarding (Settings → Mail → Forwarding) asks for two-step verification, and re-verification each time the page opens; forwarded mail appears to come from the owner                                                                                                                                                                                                                                    | <https://support.microsoft.com/en-us/outlook/turn-on-or-off-automatic-forwarding-in-outlook-com>                                                                                                              | Confirmed (documentation)                                                |
| Neither inbox rules nor Graph ask the destination to confirm; no confirmation mail is sent                                                                                                                                                                                                                                                                                                                                   | The pages above document none                                                                                                                                                                                 | Documented by absence; confirmed live                                    |
| Microsoft 365 controls external automatic forwarding with the outbound spam policy ("Automatic - System-controlled", the default and **Off** for most tenants since 2021; "On"; "Off"), remote domains and mail flow rules; any block wins. A blocked message bounces with `5.7.520 Access denied, Your organization does not allow external forwarding. Please contact your administrator for further assistance. AS(7555)` | <https://learn.microsoft.com/en-us/defender-office-365/outbound-spam-policies-external-email-forwarding>                                                                                                      | Confirmed (documentation)                                                |
| Graph exposes no read of the tenant's forwarding policy to a mailbox user, and no read of the mailbox's own forwarding settings (`mailboxSettings` has none)                                                                                                                                                                                                                                                                 | <https://learn.microsoft.com/en-us/graph/api/resources/mailboxsettings?view=graph-rest-1.0>                                                                                                                   | Documented by absence                                                    |
| The OAuth device authorization grant works against `/common`, `/consumers` and `/organizations`, including personal accounts                                                                                                                                                                                                                                                                                                 | <https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-device-code>                                                                                                                             | Confirmed (documentation)                                                |
| Microsoft 365 web apps moved to `outlook.cloud.microsoft`; `outlook.office.com` and `outlook.office365.com` redirect there                                                                                                                                                                                                                                                                                                   | Microsoft 365 message center MC1188995 (November 2025), as reported by <https://mc.merill.net/message/MC1188995>                                                                                              | Secondary source; the settings origins accept all of them                |

**Decision: redirect, not forward.** The rule's action is **Redirect to** (`redirectTo`). A
forward re-sends the message as the mailbox owner, so the `mail.anthropic.com` DKIM signature and
`From` are gone, and Agent Harbor's inbound bridge, which accepts only mail that is DKIM-signed and
DMARC-aligned for the profile's domains, drops it. A redirect keeps the original message. Whether
Exchange keeps the signature valid while redirecting is uncertain (table above), and Microsoft 365
features that rewrite message bodies, such as Safe Links in Microsoft Defender for Office 365, may
break it. The delivery probe of the `Verify` step is what proves delivery. If the live
verification shows that redirected mail fails DKIM, Outlook joins the providers that cannot
forward by sender, and the playbook stops with `sender-scoped-forwarding-unavailable` and the
fallbacks, rather than weakening the inbound bridge's sender authentication.

**Sender condition.** For each profile domain the rule lists `@<domain>` (`@mail.anthropic.com`)
in `senderContains`, the condition Outlook on the web shows as "Sender address includes". The
leading `@` matters: `senderContains` is a substring match, and a bare `mail.anthropic.com` also
matches `someone@notmail.anthropic.com`. `@mail.anthropic.com` still matches
`someone@mail.anthropic.com.attacker.example`. Only mail from a sender who chose that address is
forwarded that way, and the inbound bridge drops it because it carries no aligned
`mail.anthropic.com` signature. No correspondent of the operator is affected.

##### Steps

| Step                   | Kind              | Browser variant (default)                                                                                                                                                                                                                                                                                                                                    | API variant (`--via api`)                                                                                                                                                                       |
| ---------------------- | ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `open-rules`           | `Browser` / `Api` | `goto` the rules page (personal: `https://outlook.live.com/mail/0/options/mail/rules`; work: `https://outlook.office.com/mail/options/mail/rules`, which may redirect to `outlook.cloud.microsoft`); a throw-away profile meets the `sign-in` step-up first; `wait_for` the heading "Rules"                                                                  | Obtain the token (below); `GET /me/mailFolders/inbox/messageRules`                                                                                                                              |
| `read-state`           | `Browser` / `Api` | Read every rule (below) and, on the Forwarding page (`…/options/mail/forwarding`), whether mailbox forwarding is on and to which address. On Outlook.com opening that page is itself a step-up (Microsoft re-verifies the owner), which the runner handles as any other                                                                                      | Map each `messageRule` to a `ForwardingFilter`. Mailbox forwarding is not readable: rule 2 of the gate is reported unchecked                                                                    |
| `create-redirect-rule` | `Browser` / `Api` | Button "Add new rule"; textbox "Name your rule" = `Agent Harbor login mail`; combobox "Select a condition" → option "Sender address includes"; its textbox = `@<domain>` and Enter, per domain; combobox "Select an action" → option "Redirect to"; its textbox = the inbound address and Enter; leave "Stop processing more rules" unchecked; button "Save" | `POST /me/mailFolders/inbox/messageRules` with `displayName` `Agent Harbor login mail`, `sequence` after the last rule, `isEnabled: true`, `conditions.senderContains` and `actions.redirectTo` |
| `verify`               | `Verify`          | Re-read as in `read-state`, then the gate (below) and the delivery probe                                                                                                                                                                                                                                                                                     | `GET` the rules again, then the gate and the delivery probe                                                                                                                                     |

There is no `AwaitConfirmation` step and no `ForwardingSetupSession`, because nothing is
confirmed. "Stop processing more rules" stays off so that the new rule does not stop the
operator's later rules from acting on Anthropic mail (least change). The rule is created at the
end of the list (`sequence`), so that it runs after the operator's own rules.

**Idempotency.** An enabled rule that redirects to the inbound address and whose sender condition
passes the gate makes `create-redirect-rule` `already-satisfied`. A rule that sends to the
inbound address by `forwardTo` or `forwardAsAttachmentTo` does not satisfy it, because that mail
fails sender authentication. The playbook creates the redirect rule and notes the other rule in
the report without changing it. Only the operator could have created such a rule, by hand.

##### Reading the rules page

| State or action    | How the playbook finds it                                                                                                                                                                                                                                                                                                                                                                                    |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Rules loaded       | The heading "Rules" and the button "Add new rule" within the Settings dialog                                                                                                                                                                                                                                                                                                                                 |
| One rule           | A row of the rule list: its name, its switch (role `switch`; checked means enabled), and its expand control. The playbook expands each row and reads the summary text, which names the conditions ("Sender address includes", "From") with their values, and the actions ("Redirect to", "Forward to", "Forward as attachment") with their recipients. The playbook never clicks "Save" on an existing rule. |
| Mailbox forwarding | On the Forwarding page: the switch "Enable forwarding" and the textbox "Forward my email to"                                                                                                                                                                                                                                                                                                                 |

The reader fails closed as the Gmail reader does: a rule summary that mentions the inbound
address but does not parse, a rule that names it other than as a recipient of one of the three
actions, more than 200 rules (the reader refuses rather than read part of the list), or a locator
that matches several elements end the run with `unexpected-page`. All labels are confirmed by the
live verification and kept in one table (`OutlookUiLocators`).

##### Graph sign-in for the API variant

- **`--graph-access-token-file <FILE>`**: a token the operator obtained elsewhere, with the scope
  `https://graph.microsoft.com/MailboxSettings.ReadWrite`. The CLI reads the file once and holds
  the token in memory only. It never prints, logs or stores the token, as for
  `--gmail-access-token-file`.
- **`--graph-device-code --graph-client-id <ID>`**: the device authorization grant (RFC 8628,
  <https://www.rfc-editor.org/rfc/rfc8628>) against
  `https://login.microsoftonline.com/{consumers|organizations}/oauth2/v2.0/devicecode` (`consumers`
  for `personal`, `organizations` for `work`), with the scope above and **without**
  `offline_access`, so that Microsoft issues no refresh token. The CLI prints Microsoft's
  `verification_uri` and `user_code` on stderr. The operator signs in in any browser. The CLI
  polls the token endpoint at the returned `interval`: it waits on `authorization_pending`, adds
  5 seconds on `slow_down`, and stops on `authorization_declined` or `expired_token`
  (`graph-sign-in-failed`). The token lives in memory for the run only.
- **No built-in client id.** Agent Harbor ships no Entra app registration in part B. The operator
  registers one (multi-tenant and personal accounts, "Allow public client flows" on, delegated
  `MailboxSettings.ReadWrite`) or uses a token file. Microsoft 365 tenants that disable user
  consent need an administrator to consent to that app once. **Decision (2026-10-20):**
  `--graph-client-id` stays operator-supplied; `--graph-device-code` without it is refused before
  anything is created, and the message says how to register an app or to use a token file.
- A Graph answer of `401` or `403` (`ErrorAccessDenied`) is reported as `provider-api` with
  Graph's error code and the hint that the token needs `MailboxSettings.ReadWrite`. A Graph error
  never carries the token, and the rule body sent is never logged, because it holds the inbound
  address.

##### Scope gate (Outlook)

Outlook's `ForwardingModel` is `RuleOnly` (see
[Scope and delivery verification step](#scope-and-delivery-verification-step)):

1. At least one **enabled** rule **redirects** to the inbound address.
2. Mailbox forwarding (the Forwarding page) does not target the inbound address. The browser
   variant reads it. The API variant cannot, and reports it unchecked. That is acceptable for
   three reasons. The inbound address is a secret that only this run and the operator know. The
   playbook never writes it on the Forwarding page. And Outlook's mailbox forwarding re-sends mail
   as the owner, which the inbound bridge drops, so such forwarding exposes mail without ever
   letting a login succeed, and the operator would notice it.
3. Every rule that sends to the inbound address (`forwardTo`, `forwardAsAttachmentTo` or
   `redirectTo`; enabled or not) has a sender condition, and every member of it is a profile
   domain: in `senderContains`, `@<domain>`, compared case-insensitively; in `fromAddresses`, an
   address whose domain is a profile domain. When both are present, both must be scoped, because
   "any of" across the two would let the unscoped one through if the AND semantics are not as
   documented. A rule whose only conditions are not sender conditions (`subjectContains`,
   `headerContains`, …) fails with `filter-not-sender-scoped`. Exceptions only narrow a rule and
   are accepted.
4. The delivery probe, when one is supplied (as for every provider).

##### Microsoft 365 tenant policy

A mailbox user cannot read the tenant's forwarding policy (table above), so the playbook cannot
check it before it creates the rule, and a rule that the policy blocks is created normally and
then forwards nothing. The playbook handles this as follows:

- For `--microsoft-account work`, the report always carries a note: the tenant may block
  automatic external forwarding (the outbound spam policy setting "Automatic forwarding rules",
  a remote domain that disallows automatic forwarding, or a mail flow rule). Then each
  forwarded message bounces to the owner with `5.7.520 Access denied, Your organization does not
allow external forwarding`, and the administrator must allow forwarding to
  `mail.agent-harbor.com` for this mailbox. The note names the bounce text so that the operator
  can recognize it in their inbox.
- When a delivery probe is supplied and it fails for a `work` account, `Verify` fails with
  `delivery-probe-failed`, and its hint names the policy and the bounce. The playbook does not
  read the mailbox to look for the bounce: reading mail needs `Mail.Read`, which this playbook
  never requests. **Decision (2026-10-20):** no `Mail.ReadBasic` either; a tenant block is named
  by the standing note and the probe hint only. The rule stays in place, because it is inert while the policy blocks it. The
  report lists it with its undo, and the fallbacks are offered.
- Outlook.com personal accounts have no tenant policy. A failed probe there gets the generic
  hint, which includes the DKIM uncertainty above.

##### Step-up detectors (Microsoft)

Checked in this order: markers (headings) first, then URL paths, then the host-wide detectors.
All are provisional until the live verification confirms them, as Google's are.

| Detector                                                                                                              | Kind            |
| --------------------------------------------------------------------------------------------------------------------- | --------------- |
| Heading "Approve sign in request"                                                                                     | `device-prompt` |
| Heading "Enter code"                                                                                                  | `emailed-code`  |
| Heading "Enter password"                                                                                              | `password`      |
| Heading "Verify your identity"                                                                                        | `unknown`       |
| `account.live.com` with the path prefixes `/proofs/` and `/identity/confirm` (personal-account identity verification) | `unknown`       |
| `login.live.com` with the path prefixes `/login.srf`, `/oauth20_authorize.srf` and `/ppsecure/`                       | `sign-in`       |
| `login.microsoftonline.com` and `login.microsoft.com`, any path (work accounts; the tenant id is part of the path)    | `sign-in`       |

"Stay signed in?" on these hosts is part of sign-in, and the operator answers it. A throw-away
profile starts at the sign-in step-up, as for Gmail. A rule edit is not known to trigger a
step-up; the Forwarding page does on Outlook.com.

##### Failure codes (Outlook)

`unexpected-page` (the reader), `provider-api` (Graph), `graph-sign-in-failed` (device code
declined or expired), `scope-violation` with `filter-not-sender-scoped` or
`no-filter-forwards-to-inbound`, and `delivery-probe-failed` with the tenant-policy hint.
`sender-scoped-forwarding-unavailable` applies only if the live verification shows that
redirected mail fails DKIM. **Decision (2026-10-20):** if it does, Outlook becomes that refusal
with the fallbacks, as [Decision: redirect, not forward](#outlook--microsoft-365-playbook-part-b)
says; nothing beyond that is built before the live check.

#### Yahoo Mail playbook (part B)

> **Status:** ◐ Implemented 2026-10-20 (M23 part B) and tested against the hermetic Yahoo-like
> mock (`crates/ah-credentials/src/forwarding_setup/yahoo.rs`); not run against a real account.
> Yahoo documents no per-sender forward. This playbook is therefore mostly the honest refusal.
> **Decision (2026-10-20):** the forward path stays gated behind
> `YahooUiLocators::FORWARD_PATH_CONFIRMED` (`false`) until the live check; with it off, a
> production run that finds a forward stops with `forward-path-unconfirmed` and the fallbacks, and
> only the hermetic mock exercises the path.

**What Yahoo supports** (researched 2026-10-20):

| Fact                                                                                                                                                                                                                                       | Source                                                                                                                                                                                                                                  | Confidence                                                         |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------ |
| Forwarding is Settings → More Settings → Mailboxes → the primary mailbox → Forwarding: enter an address, click "Verify", and follow the instructions sent to that address. It forwards "a copy of incoming messages", that is **all** mail | <https://help.yahoo.com/kb/SLN22028.html>                                                                                                                                                                                               | Confirmed (documentation; the page describes the older desktop UI) |
| Forwarding needs Yahoo Mail Plus and is "not available in all locales"                                                                                                                                                                     | <https://help.yahoo.com/kb/SLN22028.html>                                                                                                                                                                                               | Confirmed (documentation)                                          |
| Filters (Settings → More Settings → Filters → "Add new filters", at most 500, applied top-down) sort new mail "to a folder or trash"                                                                                                       | <https://help.yahoo.com/kb/SLN28071.html>                                                                                                                                                                                               | Confirmed (documentation)                                          |
| A filter with a "Forward to" action                                                                                                                                                                                                        | Some 2026 third-party guides describe one (for example <https://againstdata.com/guides/email-forwarding-in-yahoo>); older guides say Yahoo cannot forward by sender (<https://clean.email/blog/email-management/yahoo-mail-forwarding>) | **Unconfirmed**                                                    |
| Who sends the forwarding verification mail, its DKIM signing domain, and where its link points                                                                                                                                             | Not documented                                                                                                                                                                                                                          | **Unknown**: the live verification samples it                      |

**The trap in Yahoo's verification.** On the documented page, verifying an address is how
mailbox-wide forwarding is turned **on**. The address cannot be registered first and used by a
filter later, as Gmail allows, without the whole inbox being forwarded in between. Rule 3 of the
step model ("until the filter exists nothing is forwarded") rules that out. So the playbook
**never writes the Mailboxes → Forwarding page**. It only reads it, to report mailbox-wide
forwarding for the gate.

##### Steps

1. **`open-settings`** (`Browser`): `goto` `https://mail.yahoo.com/`, follow the link "Settings"
   and then "More Settings". A throw-away profile meets the `sign-in` step-up first.
2. **`read-state`** (`Browser`): on "Mailboxes", read the primary mailbox's Forwarding region:
   whether forwarding is on and to which address. If the region is missing or offers an upgrade
   to Mail Plus, that is recorded as `unavailable`. On "Filters", read each filter's criteria and
   action.
3. **`probe-filter-editor`** (`Browser`, read-only): button "Add new filters", read the editor's
   action controls, then "Cancel". It never saves. The result is one of:
   - **`no-forward-action`**: the editor offers folder moves only. The run stops with
     `sender-scoped-forwarding-unavailable` (reason `no-per-sender-forward`). The report says that
     nothing was changed and lists the fallbacks.
   - **`forward-needs-mailbox-forwarding`**: a forward action exists, but it offers only
     addresses verified on the Mailboxes page, or it requires Mail Plus forwarding to be on. The
     run stops with `sender-scoped-forwarding-unavailable` (reason
     `verification-enables-forward-all`). The fallbacks are the same.
   - **`forward-verifies-itself`**: the forward action takes an address and verifies it without
     turning on mailbox-wide forwarding. The run continues with step 4. For a **production**
     target, step 4 runs only after the live verification has confirmed these controls and set
     `YahooUiLocators::FORWARD_PATH_CONFIRMED`. Until then the run stops with
     `sender-scoped-forwarding-unavailable` (reason `forward-path-unconfirmed`), and the report
     asks the operator to report the editor's controls. The hermetic mock exercises the path.
4. **`create-forward-filter`** (`Browser`): open a `ForwardingSetupSession` with
   `yahoo-forwarding-confirmation`. Then "Add new filters": the textbox "Filter name" =
   `Agent Harbor login mail`; criterion "From" with "contains" and `@<domain>` (one filter per
   profile domain if the editor takes one value only); the forward action with the inbound
   address; "Save". Yahoo then sends its verification mail to the inbound address.
5. **`await-confirmation`** (`AwaitConfirmation`): take the confirmation. A link is followed by the
   cookie-less `ConfirmationFollower` on Yahoo's confirmation origins (provisional:
   `https://mail.yahoo.com`, `https://login.yahoo.com`). A code is typed into the editor by a
   `Browser` step. If the link turns out to require the account's session, the live verification
   decides between opening it in the setup window (the confirmation origins then become dialog
   origins) and the refusal.
6. **`verify`** (`Verify`): re-read, then apply the gate (`RegisteredAddress` model: the
   destination shows as verified, Mailboxes → Forwarding does not target the inbound address,
   every filter forwarding to it is scoped by `From`), then run the delivery probe.

**Ordering.** The filter exists before Yahoo confirms its destination. Until the destination is
confirmed, nothing is forwarded. This is the order Yahoo imposes, and it does not break rule 3
of the step model, because the filter is sender-scoped from the start.

##### Locators, step-up detectors and the confirmation profile

- **Locators** (`YahooUiLocators`): the links "Settings", "More Settings", "Mailboxes" and
  "Filters"; the button "Add new filters"; within the editor, the textbox "Filter name", the
  criterion rows ("From", "To/Cc", "Subject", "Body") with their "contains" comboboxes, and the
  action region whose options name a folder or a forward. A forward action is recognized by an
  option or a control whose accessible name starts with "Forward". All of these are taken from
  Yahoo's help pages and third-party guides and are confirmed live. The reader fails closed as
  Gmail's does.
- **Step-up detectors** (provisional): `login.yahoo.com` with the path prefix
  `/account/challenge/password` (`password`), `/account/challenge/push` (`device-prompt`, Yahoo's
  Account Key), `/account/challenge/` (`unknown`), and `/` (`sign-in`, checked last); the
  headings "Verify it's you" (`unknown`) and "Enter password" (`password`).
- **Confirmation profile** `yahoo-forwarding-confirmation`, a built-in profile, refused as a login
  sender like `google-forwarding-confirmation`. Its sender domains are **provisional**:
  `yahoo.com` and `yahoo-inc.com` (Yahoo's own domains; exact DKIM-domain match, as for every
  profile). The live verification samples Yahoo's verification mail and narrows the list. The
  profile is safe while provisional, because a `ForwardingSetupSession` only accepts it while a
  Yahoo setup run waits for its confirmation.

##### Failure codes (Yahoo)

`sender-scoped-forwarding-unavailable` with the reason `no-per-sender-forward`,
`verification-enables-forward-all` or `forward-path-unconfirmed` (exit non-zero; the mailbox
created by `setup` stays, and the report says that nothing changed at Yahoo); `unexpected-page`;
`confirmation-timed-out`; `untrusted-confirmation-link`; `scope-violation`; and
`delivery-probe-failed`.

#### Visible-window hardening (part B)

> **Status:** ✓ Implemented 2026-10-20 (M23 part B, from the part A2 review): the evidence fields,
> the CLI's recomputation, the host's repair, the pre-launch and post-launch headed checks and the
> test seam, tested against a real headed Chromium under Xvfb. Mixed-DPI and macOS / Windows
> placement are covered by the live verification only.

Part A2's evidence proves that the window is not minimized, is large enough, and reports itself
`visible`. It misses two cases:

1. **A window placed outside every screen.** With `--browser-profile`, Chromium restores the
   window placement saved in the profile. A placement saved on a monitor that is now disconnected,
   or a window manager that keeps windows off-screen, leaves a `normal` 1280 × 800 window that
   nobody can see. `document.visibilityState` stays `visible` in that case, because the window is
   neither minimized nor covered.
2. **A browser made headless by its wrapper.** The host launches with `headless: false`, but
   distribution wrappers add their own flags. For example, Debian's `chromium` wrapper adds
   `$CHROMIUM_FLAGS`, and wrappers of other distributions read flags files. A `--headless` added
   there produces a browser with no window at all, while the host constant claims "headed".

##### On-screen check

- The evidence gains `bounds` (`left`, `top`, `width`, `height` from CDP
  `Browser.getWindowForTarget`), `workAreas` (the work area of every connected display, from
  Electron's `screen.getAllDisplays()` in the automation host,
  <https://www.electronjs.org/docs/latest/api/screen#screengetalldisplays>), `pageScreen` (the
  page's `screen.availLeft`, `availTop`, `availWidth` and `availHeight`, as a cross-check and as
  the fallback when the host reports no display,
  <https://drafts.csswg.org/cssom-view/#the-screen-interface>), and `placement` (`global` or
  `compositor`).
- **Rule:** the window's rectangle must overlap one work area by at least 400 × 300 pixels (the
  minimum size of check 2). The host computes this to decide whether to repair. The Rust side
  computes it again from the raw numbers in `VisibilityEvidence::is_visible`, so a host bug that
  reports `onScreen: true` cannot pass a production run.
- **Repair once, then refuse.** If the check fails, the host performs the single repair attempt of
  part A2: `Browser.setWindowBounds` with `windowState: "normal"`, and then, in a second call
  (CDP does not combine a state with a position), `left`, `top`, `width` and `height` that
  center the window in the primary display's work area (`screen.getPrimaryDisplay().workArea`),
  clamped to that area and at least 400 × 300. Then it reads the evidence again (`restoreAttempted`
  and `moved` are true). If the window is still off-screen, setup stops with `window-not-visible`
  ("the window lies outside every screen"; the coordinates and screen sizes are in the message,
  and they are not secret) before anything is created.
- **Wayland.** Under a Wayland compositor (the host launches with `--ozone-platform=wayland` when
  `WAYLAND_DISPLAY` is set), a client cannot position its window: xdg-shell has no position
  request (<https://wayland.app/protocols/xdg-shell>), the compositor places it, and CDP is not
  expected to report global coordinates. There the check records `placement: "compositor"` and
  does not apply. Checks 1–3 and the headed check still apply. X11 (including Xvfb), macOS and
  Windows are `global`. Because `compositor` switches the rule off, the CLI does not take it on
  the host's word: it accepts it only on Linux when the host's environment names a Wayland socket
  (the display session's or the inherited `WAYLAND_DISPLAY`), and otherwise stops with
  `window-not-visible`.
- **Coordinates.** CDP bounds and Electron's display geometry are both in device-independent
  pixels. Mixed-DPI multi-monitor setups on Windows are a known risk, and the live verification
  covers them on each OS.
- **Again at each step-up.** The runner already brings the window to the front before a step-up
  prompt. It now also asks for `verify_visible` (with its one repair). A window that cannot be
  shown at that point ends the run with `window-not-visible`, the applied changes, and the
  pending confirmation login closed, because the operator cannot complete a step-up in a window
  they cannot see.

##### Headed check

- **Before launch.** The host refuses to launch (`window-not-visible`, before anything is created)
  when the environment that the browser would inherit has a variable whose value contains
  `--headless`, compared case-insensitively. The refusal names the variable and not its value.
  This covers `CHROMIUM_FLAGS` and every other wrapper variable without listing them. The host also
  refuses an executable whose file name is a headless-only build (`chrome-headless-shell`,
  `headless_shell`). The same scan refuses `--remote-debugging-port` in those values, extending
  part A2's argument check.
- **After launch (authoritative).** A wrapper can also read flags from files, which the host
  cannot inspect. So the evidence gains `product` and `userAgent` from CDP `Browser.getVersion`
  (<https://chromedevtools.github.io/devtools-protocol/tot/Browser/#method-getVersion>). This is
  read at the browser level, so the stealth init script and the page cannot change it. `headed`
  is true only if the host constant is `false` **and** neither value contains `HeadlessChrome`,
  which Chromium's headless mode reports in both. The Rust side checks both strings again. On
  Linux, when the host knows the browser's process id, it also reads `/proc/<pid>/cmdline` and
  treats any `--headless` argument as headless.
- A headless browser cannot be repaired. Setup stops with `window-not-visible` ("the browser runs
  headless") and closes the browser.

##### Test seam

The hermetic end-to-end tests must place a real window off-screen. The host accepts one
test-only action, `placeWindow` (bounds), and only on a session whose settings origins are all
loopback, which is how a hermetic target is opened. The action can only move the window. It
reads nothing, and a production session refuses it. A wrapper script that the test puts first on
`PATH` as `google-chrome` and that adds `--headless=new` exercises the headed check against a
real browser. **Decision (2026-10-20):** the seam stays in the production host, loopback-only;
`test_setup_browser_refuses_offscreen_window` proves that a production session refuses it.

#### Part B implementation notes

> **Status:** ✓ Implemented (M23 part B, 2026-10-20).

Where the implementation settles details the part B sections leave open:

- **Code.** `crates/ah-credentials/src/forwarding_setup/outlook.rs` (`OutlookUiPlaybook`,
  `OutlookUiLocators`, the rule-summary reader, the notes and probe hint), `graph_api.rs`
  (`GraphRules`, `DeviceCodeSignIn`, `GraphApiPlaybook`), `yahoo.rs` (`YahooUiPlaybook`,
  `YahooUiLocators`, `EditorProbe`), `scope.rs` (`ForwardingModel`, `SenderCondition`,
  `ForwardAction`, `GlobalForwarding::Unreadable`), `browser.rs` (the part B evidence fields and
  `VisibilityEvidence::is_visible`); `crates/ah-cli/src/credentials/email_forwarding_playbook.rs`
  (the options and their refusals) and `setup_browser.rs`; `electron-app/src/main/setup-browser.ts`
  (the host's checks, repair and seam); the mocks in
  `crates/ah-cred-test-server/src/webmail/{outlook,yahoo}.rs`.
- **Steps.** The spec's `open-rules` / `read-state` (Outlook) and `open-settings` / `read-state`
  (Yahoo) are the runner's state read (`Playbook::observe`), which runs before the first step and
  after every step and step-up; the transcript records them only when a step-up interrupts them
  (`observe`).
- **Outlook rules page.** Each rule row holds one `switch` (its state) and one button whose name
  is the expand control's ("Expand rule <name>" in the mock). The reader requires one of each per
  row, expands each rule by that name, and reads the items of the expanded rule's "Conditions",
  "Actions" and "Exceptions" lists (`role="list"`, one expanded at a time). An item reads
  `<label> <values>`, the values separated by `or`, `;` or `,`: "Sender address includes" maps to
  `senderContains`, "From" to `fromAddresses`; "Redirect to", "Forward to" and "Forward as
  attachment to" are the three actions. Two rules with one name make the expand locator ambiguous
  (`unexpected-page`). A rule without an "Actions" list is refused.
- **Outlook rule editor.** Outlook on the web adds each value with Enter, so the playbook selects
  the condition and the action by label, then types each value into the textbox the condition or
  the action shows ("Condition value", "Action value" in the mock) and presses Enter after each
  one (`SetupBrowser::press_enter`, the host's `press` action, which sends Enter and no other
  key). The mock models the pickers without JavaScript through the form's implicit submission
  (<https://html.spec.whatwg.org/#implicit-submission>): Enter adds the value, and text typed but
  not added is no part of the rule. The textbox names are provisional until the live
  verification.
- **More than 200 matches.** A query reports at most 200 elements; the host now also says when
  more matched (`truncated`), and `SetupBrowser::query` then fails with `BrowserError::TooMany`,
  which every reader reports as `unexpected-page`. This applies to the Gmail reader too.
- **Graph.** The rule list follows `@odata.nextLink` on the same origin, at most 20 pages. A rule
  whose `isEnabled` is missing does not count as enabled for rule 1. Errors carry Graph's
  `error.code`, never `error.message`. The rule is created with `sequence` one past the highest
  existing one.
- **Device code.** The token answer must list `MailboxSettings.ReadWrite` in `scope`; a refresh
  token, if one is sent anyway, is dropped unread. The verification URI must be `https`. The CLI
  signs in after the mailbox exists, as the Gmail token file is read then.
- **Yahoo filter list.** A row reads `<name> If <criterion>[ and <criterion>] then <action>`;
  `From contains <text>` is a sender-address substring (scoped only as `@<domain>`), `From is
  <address>` an address, any other `From` operator an unscoped member; a forward is
  `Forward to <address> (verified)` or `(verification pending)`, and the address is confirmed
  only when every filter shows it verified. The editor's action region is the group "Action"; a
  control whose name starts with "Forward" is a forward action, and an enabled textbox among them
  ("Forward to address") takes its own address. The Mailboxes region's switch is "Forward
  incoming email" with "Forwarding address"; without it the region must offer the Mail Plus
  upgrade. All provisional.
- **Step-up detectors on a hermetic target** compare the path only, as before; a detector whose
  production path prefix is just `/` (Microsoft's and Yahoo's sign-in hosts) matches the mock's
  `/<host>/…` pages only, so it cannot match every page of the mock.
- **Headed check.** `ElectronSetupBrowser` refuses a headless browser for every target, hermetic
  ones included: the backend claims a visible window, and a wrapper broke that claim. Evidence
  without `product` is not headed. The runner's re-check at each step-up runs for any visible
  backend; the window policy still enforces its verdict for production targets only.
- **Notes and hints.** `Playbook::notes` and `Playbook::delivery_failure_hint` carry the
  Microsoft notes and the probe hint; the tenant note names the login address's domain.

#### Fastmail playbook (part C)

> **Status:** ◐ Implemented 2026-10-20 (M23 part C) and tested against the hermetic Fastmail-like
> mock (`crates/ah-credentials/src/forwarding_setup/fastmail.rs`); not run against a real account.
> Every label and URL below comes from Fastmail's help pages and is confirmed or corrected by the
> M23 interactive live verification, as the Gmail labels are.

**What Fastmail supports** (researched 2026-10-20):

| Fact                                                                                                                                                                                                                                            | Source                                                                            | Confidence                                                           |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- | -------------------------------------------------------------------- |
| Forwarding is a rule: Settings → Filters & Rules → "Create rule", a condition, the action **"Send a copy to"** and the destination, "Save". Conditions narrow which messages are forwarded                                                      | <https://www.fastmail.help/hc/en-us/articles/360058753434-Email-forwarding>       | Confirmed (documentation)                                            |
| Rule conditions are "From", "To/Cc/Bcc", "Subject", "Body", "Anywhere" (and "All messages"); several conditions match "all" or "any"; a value prefixed with `NOT` excludes; at most 1,000 rules                                                 | <https://www.fastmail.help/hc/en-us/articles/1500000278122-Organizing-your-inbox> | Confirmed (documentation); the comparison labels are provisional     |
| "Send a copy" sends "the exact same message"; only delivery headers are added                                                                                                                                                                   | <https://fastmail.help/hc/en-us/articles/1500000278182-Send-a-copy>               | Confirmed (documentation of the manual action the rule action names) |
| Rules do not forward mail filed as spam or discarded; a per-address forwarding target (Settings → My email addresses) forwards all mail to that address without the spam filter                                                                 | The email-forwarding page above                                                   | Confirmed (documentation)                                            |
| Fastmail rewrites the envelope sender of forwarded mail (SRS) so SPF passes; DMARC then rests on the original DKIM signature surviving                                                                                                          | The email-forwarding page above ("enable forwarding with SRS rewriting")          | Documented; DKIM survival is **uncertain** until the delivery probe  |
| No confirmation of a forwarding destination is documented                                                                                                                                                                                       | The pages above document none                                                     | Documented by absence; confirmed live                                |
| The developer page lists the JMAP scopes an app or token is granted: `core`, `mail`, `submission`, `vacationresponse`, `contacts` and Fastmail's masked email. None covers rules, and `urn:ietf:params:jmap:sieve` (RFC 9661) is not among them | <https://www.fastmail.com/dev/>                                                   | Confirmed (documentation)                                            |
| The web app lives on `app.fastmail.com`; sign-in is under `/login`; sensitive settings ask for the password again                                                                                                                               | Observed URLs; the re-authentication heading is not documented                    | **Provisional**: the live verification confirms them                 |

**Decision: browser only.** The part A sketch named JMAP `SieveScript/set` (RFC 9661). Fastmail
exposes neither Sieve nor rules to API tokens, so `--provider fastmail --via api` is refused before
anything is created, with the reason and `--via browser` as the hint.

**Decision: a rule-only provider.** "Send a copy to" is a redirect (the original message, its
sender and its signature), and Fastmail confirms no destination. Fastmail's `ForwardingModel` is
therefore `RuleOnly`, like Outlook's: there is no `AwaitConfirmation` step and no
`ForwardingSetupSession`, and the gate's rule 1 asks for an enabled redirect to the login
address. If the live verification finds that Fastmail mails the destination a confirmation after
all, that mail arrives with no open setup login, is dropped as unsolicited and audited, and the
playbook gains a confirmation profile then.

##### Steps

| Step               | Kind      | What it does                                                                                                                                                                                                                                                                                                              |
| ------------------ | --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `create-copy-rule` | `Browser` | For each profile domain without a rule: `goto` `https://app.fastmail.com/settings/filters`, "Create rule", "Condition" = "From", "Continue", "Rule name" = `Agent Harbor login mail`, "Comparison" = "contains", "Condition value" = `@<domain>`, "Action" = "Send a copy to", "Action value" = the login address, "Save" |
| `verify-scope`     | `Verify`  | Re-read the rules, then the gate and the delivery probe                                                                                                                                                                                                                                                                   |

The state read (the runner's `observe`) covers the spec's `open-rules` and `read-state`. The editor works in the two stages Fastmail's help documents (choose the condition, "Continue", then the action; the email-forwarding page above). One rule
per domain keeps each rule at one condition, so Fastmail's "all" / "any" choice never matters for
the rules the playbook writes. A throw-away profile meets the `sign-in` step-up first. Saving a
rule may meet the password prompt; a save it interrupts is not applied, and the step re-runs
after it clears.

**Idempotency.** An enabled redirect rule to the login address whose sender condition contains
`@<domain>` and passes the gate makes the step `already-satisfied` for that domain. A second
profile domain adds its own rule and leaves the first.

##### Reading the rules

Each row of the "Rules" region reads `<name> If <condition>[ and|or <condition>…] then
<action>[; <action>…]`. A condition is `All messages` or `<field> <comparison> <value>`
(comparisons "contains", "is", "begins with", "ends with"). The reader maps a row to one
`ForwardingFilter` (action `redirect`) per "Send a copy to" recipient:

- `From contains <v>` is a sender substring (`SenderCondition::Contains`, scoped only as
  `@<domain>`); `From is <v>` an address; any other `From` comparison, or a value prefixed with
  `NOT`, is an unscoped member (`SenderCondition::Unscoped`).
- Joined by `and` ("all"), a condition on something other than the sender narrows the rule and is
  ignored. Joined by `or` ("any"), it admits mail on its own, so it is an unscoped member. "All
  messages" alone leaves the rule without a sender condition. A row mixing `and` and `or` does not
  parse.
- **Fail closed** (`unexpected-page`): a row that mentions the login address and does not parse,
  or that mentions it other than once as a "Send a copy to" recipient (in a condition, say); any
  row that was truncated (the recipients come last, so a cut row could hide the login address); more rules than a query may read; a missing or duplicated "Rules" region.

Fastmail has no mailbox-wide forwarding switch: forwarding everything is a rule with "All
messages", which the reader sees and rule 3 refuses. The forwarding targets of the account's own
addresses (Settings → My email addresses) are not read: Fastmail's help names the page but not its
labels, so a reader written now would rest on a guess, and reading it is a follow-up of the M23
live verification (the milestone's per-address forwarding item). The state therefore reports mailbox
forwarding as `Unreadable`, the gate reports rule 2 unchecked (`"globalForwardingChecked": false`),
and every report carries a note saying so. That is acceptable for the reasons given for the
Outlook API path: the login address is a secret only this run and the operator know, and the
playbook never writes it on that page.

##### Locators and step-up detectors (Fastmail)

- **Locators** (`FastmailUiLocators`): region "Rules", its rows, button "Create rule"; in the
  editor, combobox "Condition" and button "Continue", then textbox "Rule name", comboboxes
  "Comparison" and "Action", textboxes
  "Condition value" and "Action value", button "Save". Provisional.
- **Step-up detectors** (provisional): the headings "Enter your password to continue"
  (`password`) and "Two-step verification" (`unknown`); `app.fastmail.com` and `www.fastmail.com`
  with the path prefix `/login` (`sign-in`).
- **Settings origin:** `https://app.fastmail.com`. No confirmation origins, no dialog origins.

##### Scope gate, failure codes and fallbacks (Fastmail)

`RuleOnly` gate: an enabled rule redirects to the login address; every rule that sends to it is
sender-scoped (an "any" rule with a subject condition, an "All messages" rule, a bare-domain or
negated `From` all fail with `filter-not-sender-scoped`, and the operator's rule is left in place);
rule 2 unchecked. Failure codes: `unexpected-page`, `scope-violation`, `delivery-probe-failed`
(its hint: Fastmail does not apply rules to mail it files as spam, and the rule must be listed),
`step-up-timed-out`, `cancelled`, `window-closed`. A failed delivery probe offers the fallbacks.
`sender-scoped-forwarding-unavailable` applies only if the live verification shows that a copy
fails DKIM at the inbound bridge; then Fastmail becomes that refusal, as Outlook would.

#### Proton Mail playbook (part C)

> **Status:** ◐ Implemented 2026-10-20 (M23 part C) and tested against the hermetic Proton-like
> mock (`crates/ah-credentials/src/forwarding_setup/proton.rs`); not run against a real account.
> Every label, URL, the invitation sender and the acceptance page are provisional until the M23
> interactive live verification.

**What Proton supports** (researched 2026-10-20):

| Fact                                                                                                                                                                                                                          | Source                                                                                                                                                                                                 | Confidence                                                      |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------- |
| Forwarding: Settings → All settings → Forward and auto-reply → Forward emails → "Add forwarding rule", "Forward to", optional conditions ("Add condition", "If" …, a keyword), "Save", then "Send confirmation email"         | <https://proton.me/support/email-forwarding>                                                                                                                                                           | Confirmed (documentation); the condition labels are provisional |
| Conditions can be on the subject, the **sender** or attachments                                                                                                                                                               | <https://proton.me/blog/email-forwarding>                                                                                                                                                              | Documented (blog); the exact "the sender" label is provisional  |
| Forwarding needs a paid Proton Mail plan                                                                                                                                                                                      | Both pages above                                                                                                                                                                                       | Confirmed (documentation)                                       |
| The destination must accept: a non-Proton address gets an invitation and clicks "Accept forwarding"; until then the rule does not forward. A rule can be paused, edited ("Edit conditions") and deleted from its actions menu | <https://proton.me/support/email-forwarding>                                                                                                                                                           | Confirmed (documentation)                                       |
| Forwarding to a non-Proton address turns off end-to-end encryption for mail to and from the forwarded address; forwarded mail cannot be forwarded again                                                                       | <https://proton.me/support/email-forwarding>                                                                                                                                                           | Confirmed (documentation)                                       |
| Proton's Sieve filters support `fileinto`, `keep`, `discard`, `reject`, `vacation`, `expire` and others, but not `redirect`                                                                                                   | <https://proton.me/support/sieve-advanced-custom-filters>                                                                                                                                              | Confirmed by absence from the supported-action list             |
| Who sends the invitation, its DKIM domain and where "Accept forwarding" points                                                                                                                                                | Not documented                                                                                                                                                                                         | **Unknown**: the live verification samples it                   |
| Whether forwarded mail keeps the original sender's DKIM signature valid                                                                                                                                                       | Not documented; Proton re-sends from its own servers, and an ARC header from a Proton server reporting a broken DKIM signature has been reported (<https://forum.directadmin.com/goto/post?id=395709>) | **Uncertain**: the delivery probe decides                       |
| Proton publishes no settings API; Proton Mail Bridge serves IMAP and SMTP to local mail clients; its page documents nothing about forwarding                                                                                  | <https://proton.me/mail/bridge>                                                                                                                                                                        | Confirmed (documentation)                                       |

**Decision: a forwarding rule, not a Sieve filter, and no Bridge.** The part A sketch named a Sieve
filter with `redirect`, which Proton does not support. The playbook uses Proton's forwarding rules
with sender conditions instead. Bridge is irrelevant: it serves mail to local clients and cannot
configure forwarding. Proton has no API path, so `--via api` is refused before anything is created.

**Decision: the operator accepts the encryption change.** Forwarding outside Proton turns off
end-to-end encryption for mail to and from the forwarded address. `--provider proton` therefore
requires `--proton-accept-e2ee-off`, checked with the other options before anything is created;
once the options are valid, the CLI prints the consequence on stderr before the window opens.
Every report carries the note, and deleting the rule restores the encryption. (Operator decision
2026-10-21: keep the required flag rather than refuse Proton outright.)

**Decision: a registered-address provider.** Proton confirms each rule's destination, so its
`ForwardingModel` is `RegisteredAddress`. The rule doubles as the registration: its destination is
confirmed when every rule to it is "Active" or "Paused", and the rule is enabled only when
"Active".

##### Steps

| Step                     | Kind                              | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| ------------------------ | --------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `check-forwarding`       | `Browser`                         | Read only. `goto` `https://account.proton.me/u/0/mail/auto-reply`; the "Forward emails" region offers "Add forwarding rule". An "Upgrade" link instead (a free plan) stops the run with `sender-scoped-forwarding-unavailable` (reason `forwarding-needs-paid-plan`), nothing changed                                                                                                                                                                       |
| `create-forwarding-rule` | `Browser` (triggers confirmation) | "Add forwarding rule"; "Forward to" = the login address; per profile domain "Add condition" and, in its group "Condition <n>", "Condition type" = "the sender", "Comparator" = "contains", "Keyword" = `@<domain>`; with several domains "Match" = "any"; "Save"; "Send confirmation email". A condition type list without "the sender" is cancelled and the run stops with `sender-scoped-forwarding-unavailable` (`no-per-sender-forward`), nothing saved |
| `await-confirmation`     | `AwaitConfirmation`               | The `ForwardingSetupSession` takes the invitation with `proton-forwarding-confirmation`; the cookie-less `ConfirmationFollower` opens the link on Proton's confirmation origins and submits its single "Accept forwarding" form; the runner reads the list until the rule is "Active"                                                                                                                                                                       |
| `verify-scope`           | `Verify`                          | Re-read, then the gate and the delivery probe                                                                                                                                                                                                                                                                                                                                                                                                               |

- **Idempotency.** A rule to the login address that Proton shows accepted satisfies
  `check-forwarding` and `create-forwarding-rule`: whether it is scoped is the gate's decision,
  and an accepted rule is never edited. If it lacks a profile domain (the operator asked for more
  profiles than when it was made), the report notes the missing domains and the remedy (delete the
  rule, run setup again). **Decision (2026-10-21, operator):** Agent Harbor never widens an accepted
  rule itself; it reports the gap. A rule to the login address that is still "Pending" or was "Declined"
  stops the run with `unexpected-page` and the same remedy, rather than being duplicated.
- **Ordering.** The rule exists before its destination accepts it, as Proton imposes; it forwards
  nothing until then, and it is sender-scoped from the start, so rule 3 of the step model holds.
- **Acceptance without a session.** As for Gmail and Yahoo, accepting proves control of the login
  address and does not act on the Proton account, so the follower uses plain HTTP. If the live
  verification finds that Proton's acceptance page needs JavaScript (no form a plain HTTP client
  can submit), the follower's GET leaves the rule pending and the run ends with
  `confirmation-not-accepted`; the live verification then decides between opening the link in the
  setup window (the confirmation origins become dialog origins) and the manual relay
  (`ah credentials email-forwarding receive --profile proton-forwarding-confirmation --reveal`).

##### Reading the forwarding rules

- Each row of the "Forward emails" region reads `<from> <to> <status>` (status "Active",
  "Pending", "Paused" or "Declined"; what follows, such as the actions button, is ignored). The
  header row does not parse and is skipped.
- For each rule to the login address, the reader opens the row's actions button ("More actions
  for <to>"), then "Edit conditions", reads every group "Condition <n>" ("Condition type",
  "Comparator", "Keyword") and "Match", and leaves with "Cancel". Rules to other addresses are not
  opened: they send nothing to Agent Harbor.
- Conditions map as Fastmail's do: "the sender contains <v>" is a substring (scoped only as
  `@<domain>`), "the sender is exactly <v>" an address, "begins with" / "ends with" unscoped
  members; a condition on the subject, the recipient or attachments narrows the rule under "all"
  and is an unscoped member under "any". Without a "Match" choice (one condition or none) the
  reader assumes "any", the reading that never passes a broader rule. A rule without conditions
  forwards everything and fails rule 3.
- Proton has no mailbox-wide forwarding apart from these rules, so mailbox forwarding reads as off
  and rule 2 counts as checked.
- **Fail closed** (`unexpected-page`): a row that mentions the login address and does not parse or
  names it other than as the destination; an unknown status, condition type or comparator; a
  condition without a keyword; two rules to the login address (their actions buttons share a
  name); a missing or duplicated region.

##### Locators, step-up detectors and the confirmation profile (Proton)

- **Locators** (`ProtonUiLocators`): region "Forward emails", its rows and links, buttons "Add
  forwarding rule", "More actions for <to>", "Edit conditions", "Add condition", "Save", "Cancel"
  and "Send confirmation email"; textbox "Forward to"; groups "Condition <n>" with the comboboxes
  "Condition type" and "Comparator" and the textbox "Keyword"; combobox "Match". Provisional.
- **Step-up detectors** (provisional): the headings "Enter your password" (`password`, Proton's
  prompt before sensitive changes), "Two-factor authentication" (`unknown`) and "Unlock your
  mailbox" (`password`, the second password of two-password mode); `account.proton.me` and
  `mail.proton.me` with the path prefix `/login`, and the account chooser `account.proton.me/switch`
  (`sign-in`). Not the whole of
  `account.proton.me`: the settings live there too. (Part A's sketch had a host-wide detector
  there, which would have paused on every settings page.)
- **Origins:** settings `https://account.proton.me` and `https://mail.proton.me`; confirmation
  origins the same two (provisional).
- **Confirmation profile** `proton-forwarding-confirmation`, a built-in profile refused as a login
  sender like the Google and Yahoo ones. Its sender domains are **provisional**: `proton.me`,
  `protonmail.com` and `protonmail.ch` (exact DKIM-domain match). The live verification samples the
  invitation and narrows the list. It is safe while provisional for the reason Yahoo's is: a
  `ForwardingSetupSession` accepts it only while a Proton setup run waits for its invitation.

##### Failure codes and fallbacks (Proton)

`sender-scoped-forwarding-unavailable` with `forwarding-needs-paid-plan` or
`no-per-sender-forward` (nothing changed; the fallbacks listed); `unexpected-page`;
`confirmation-timed-out`; `confirmation-not-accepted`; `untrusted-confirmation-link`;
`scope-violation`; `delivery-probe-failed`, whose hint says that Proton re-sends forwarded mail
from its own servers and that DKIM survival is not confirmed. **Decision (2026-10-20):** if the
live verification shows that Proton's forwarded mail fails DKIM at the inbound bridge, Proton
becomes `sender-scoped-forwarding-unavailable` with the fallbacks, as Outlook would, rather than
the inbound bridge accepting unsigned mail.

#### Part C implementation notes

> **Status:** ✓ Implemented (M23 part C, 2026-10-20), hermetic.

- **Code.** `crates/ah-credentials/src/forwarding_setup/fastmail.rs` (`FastmailUiPlaybook`,
  `FastmailUiLocators`, `parse_fastmail_rule`) and `proton.rs` (`ProtonUiPlaybook`,
  `ProtonUiLocators`, `parse_proton_row`, `proton_sender_condition`); `scope.rs`
  (`SenderCondition::Unscoped`); `mod.rs` (`UnavailableReason::ForwardingNeedsPaidPlan`);
  `provider.rs` (models, origins, detectors, the confirmation profile); `runner.rs` (the
  provider-specific undo hints); `login_sender_profiles.rs` (`proton-forwarding-confirmation`);
  `crates/ah-cli/src/credentials/email_forwarding_playbook.rs` and `email_forwarding.rs` (the
  options and refusals); the mocks `crates/ah-cred-test-server/src/webmail/{fastmail,proton}.rs`.
- **Applied changes.** Fastmail records `redirect-rule-created` per rule, whose undo names Settings
  → Filters & Rules. Proton records `sender-filter-created` for the rule and
  `forwarding-address-confirmed` when it is accepted; the undo is deleting the rule (its actions
  menu), which also restores end-to-end encryption.
- **Mocks.** The Fastmail-like mock renders the rule list and a one-condition, one-action editor
  in Fastmail's two documented stages (the condition, "Continue", then the rest); the Proton-like
  mock renders the rule list, the actions menu, the editor whose "Add condition" re-renders the
  dialog from the submitted form (a person's typed values survive, as in Proton's editor), the
  "Send confirmation email" step and the acceptance page. Both refuse an incomplete rule as the
  real editors do, challenge a save on request and render no `data-*` attributes.
- **Review (2026-10-21).** Both readers refuse any truncated row, not only one that shows the
  login address, because a row cut before its recipients could hide a rule to it; the Fastmail
  playbook follows the documented "Continue" stage; Proton's account chooser (`/switch`) is a
  sign-in step-up; the CLI prints Proton's encryption consequence before setup proceeds. Operator
  decisions on the part C questions: (a) keep `--proton-accept-e2ee-off`; (b) never widen an
  accepted Proton rule, report the gap; (c) Fastmail's per-address forwarding targets are not read
  yet, because Fastmail documents the page but not its labels, and a hermetic reader would model a
  guess; the read is an explicit follow-up item of the milestone, after the live verification
  samples the page.

### 5. Tier-2 Interactive Setup Agent Contract (CM5)

> **Status:** ◐ Part T2A implemented (Credential-Automation M23, 2026-10-21): the harness, the tools,
> the gate, the arrival record and activation, the custom web-mail mock and the CLI surface, tested
> with a scripted policy (hermetically, and in a headed real Chromium). Part T2B implemented
> (2026-10-21): `LlmSetupPolicy` on the deployment's LLM API proxy, tested against a recorded
> chat-completions transcript and, in a headed real Chromium, against the proxy's scenario
> playback; without a configured proxy a run stops with `no-llm-endpoint` before anything is
> created. The operator-run live-model evaluation (part T2B step 4) and a run against a real
> web-mail are pending. Part T2C (fallbacks, § 6) is implemented (hermetic). The operator decisions are at the
> end of this section; where the implementation settles details, see
> [Part T2A implementation notes](#part-t2a-implementation-notes) and
> [Part T2B implementation notes](#part-t2b-implementation-notes).

Serves: CRED-AREQ4, CRED-AREQ8, CRED-AREQ9.

Tier 2 configures a sender-scoped forwarding rule in a web-mail whose settings pages no shipped
playbook knows. A model chooses the clicks; everything that decides whether the result is safe is
deterministic code that the model cannot influence. This section replaces the sketch in
[§ 2 "Tier 2"](#tier-2--agent-driven-interactive-automation-universal-fallback-via-ah-browser-and-ah-desktop)
where the two differ.

#### Scope

- **Web-mail only in M23.** `--mode agent-interactive` drives a web-mail in the visible setup
  window of [§ 4](#visible-window-browser-backend): custom corporate web-mail, self-hosted suites,
  regional providers, and a Tier-1 provider whose playbook stopped with `unexpected-page`
  because its pages changed (the report says the run was agent-driven).
- **No native desktop mail clients.** Rules in Apple Mail, Thunderbird and Outlook for desktop run
  in the client, and only while it runs, so they cannot forward unattended; a server-side rule
  that such a client edits is reachable through the provider's web-mail. The harness offers no
  desktop surface, and a run asked for one refuses with `desktop-client-unsupported` and the
  fallbacks. Its tool interface does not depend on the browser, so an `ah desktop` surface can be
  added later (operator decision 5).
- **`--mode auto`** runs the Tier-1 playbook when `--provider` names one. When that playbook stops
  with `unexpected-page`, `auto` prints the `--mode agent-interactive` command and stops. It never
  starts Tier 2 by itself, because Tier 2 sends page content to a model and the operator chooses
  that.

#### Architecture

| Component                               | Where                                                                | Role                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| --------------------------------------- | -------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SetupAgentHarness`                     | `ah_credentials::forwarding_setup::agent` (new)                      | Owns the loop: builds each observation, validates and executes each tool call, enforces the budget, the origin allowlist, the sensitive-field rule and the approvals, records every action, runs the gate. Deterministic. Runs in the CLI process on the operator's machine, inside the trusted credential broker boundary, never inside a coding agent's sandbox.                                                                                                                                                                                                                                                                                          |
| `SetupAgentPolicy` (trait)              | same module                                                          | The only non-deterministic seam: given the fixed task and the transcript of observations, returns the next tool call. Modelled on `ah_manager_agent::decision::llm::ManagerLlm` and its `ScriptedManagerLlm`.                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `ScriptedSetupPolicy`                   | same module, feature `test-support`                                  | A deterministic policy that replays scripted tool calls; used by the hermetic tests of part T2A, including adversarial scripts.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `LlmSetupPolicy`                        | `ah-cli` (part T2B)                                                  | Speaks the OpenAI-style `POST {base}/chat/completions` API with native `tools` / `tool_calls`, as `HttpManagerLlm` does for text. The endpoint is the one `ah ask` resolves for local agents (`AgentLlmEndpoint` in `crates/ah-cli/src/parallel_query.rs`, built by `crates/ah-cli/src/ask_engine.rs`): the deployment's LLM API proxy (`crates/llm-api-proxy`), which holds the provider credential, including subscription credentials (`subscription_mode.rs`), and emulates tool calls for browser-backed models (`tool_calling.rs`). `--llm-model` overrides the proxy's default model. Without an endpoint, setup refuses before anything is created. |
| `SetupBrowser` / `ElectronSetupBrowser` | existing ([§ 4](#visible-window-browser-backend))                    | The visible window and its closed action set, extended with the read actions `outline` and `readText`, element references, and a `sensitive` flag (below).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `ForwardingSetupSession`                | existing ([§ 4](#forwardingsetupsession-contract))                   | Takes the provider's forwarding-confirmation mail; the harness, not the model, holds what it returns.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Delivery probes and activation          | `ah_credentials::forwarding_setup::gate` (new), login-mailbox routes | The gate below.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |

**Decision: an in-process harness, not a coding agent.** Claude Code, Codex and the other agents
that `ah agent` and `ah-agents` launch bring their own shell, file and web tools, and write
transcripts that would hold page text. Exposing setup tools to them through MCP (as
`ah desktop mcp-server` does for desktop automation) adds tools; it removes none. The harness is
instead the only executor of tool calls, so the tool list given to the model is the allowlist,
and a call outside it is rejected, as the delegated-agent Tool Gateway
(`crates/ah-delegated-agent-session/src/tool_gateway.rs`) does for delegated agents.

#### Inputs the harness supplies, never the page

The operator and Agent Harbor's own records supply every value that decides what the rule does.
Nothing on a page can change them:

- **Settings origins.** `--webmail-url <URL>` (https; loopback only for a hermetic target) names
  the page setup opens. The harness derives its origin and shows the operator
  "The setup agent may act only on `<origin>`", with any `--extra-origin <ORIGIN>` (for a separate
  settings host). The operator confirms at a terminal prompt. Without a terminal, or without
  confirmation, setup stops before anything is created. These origins become the backend's
  settings origins; `goto` and every action are refused elsewhere, as in Tier 1.
- **Sender domains.** From `--sender-profile` (default `claude`), resolved as in Tier 1.
- **The login address.** From the login mailbox setup creates. It is a secret, so it is never
  sent to the model (see [Redaction](#redaction)).
- **The confirmation sender.** The provider's forwarding-confirmation mail comes from a domain
  that no built-in profile names. `--confirmation-sender-domain <DOMAIN>` supplies it (default:
  the registrable domain of the web-mail origin, shown for confirmation with the origin). The
  harness builds a setup-scoped forwarding-confirmation profile from it, which lives only for this
  `ForwardingSetupSession`. It is refused when the domain equals, contains or is contained in a
  domain of any login sender profile or the deployment's own mail domain, so neither a page nor a
  mistyped option can turn the session into a reader of login mail.
- **The account's mail address.** The address the negative probe is sent to (below): from the
  account's registry metadata, or `--account-email`, confirmed by the operator.

#### Tools

The model sees exactly these tools. Elements are named by **references** (`e1`, `e2`, …) that the
latest `outline` assigned. A reference is valid until the next navigation or mutating action. The
host resolves it to the DOM node it was built from (Chrome DevTools Protocol
`Accessibility.getFullAXTree` and `DOM.resolveNode`,
<https://chromedevtools.github.io/devtools-protocol/tot/Accessibility/>), and `FormBrowser`
resolves it from its markup for the hermetic tests.

| Tool                                       | Kind                  | Result or effect                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ------------------------------------------ | --------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `outline()`                                | read                  | The active page's path (origin and path; no query or fragment), its headings, and its landmarks and interactive elements: reference, role, accessible name (at most 120 characters), the value of a form control, checked, selected, expanded and disabled states, a select's options (at most 50), and `sensitive` (below). At most 400 elements and 48 KiB; `truncated` says when more exist. No static paragraph text.                     |
| `read_text(ref)`                           | read                  | The text of one element, at most 2 KiB, with `truncated`.                                                                                                                                                                                                                                                                                                                                                                                     |
| `goto(path)`                               | mutating (navigation) | Loads a path on a confirmed origin.                                                                                                                                                                                                                                                                                                                                                                                                           |
| `click(ref)`, `press_enter(ref)`           | mutating              | As in Tier 1.                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `check(ref, checked)`                      | mutating              | Sets a checkbox or radio button.                                                                                                                                                                                                                                                                                                                                                                                                              |
| `select(ref, option)`                      | mutating              | Chooses an option that the outline listed.                                                                                                                                                                                                                                                                                                                                                                                                    |
| `fill(ref, slot)`                          | mutating              | Types a **slot**, never free text: `login_address`, `sender_domain:<i>` (`mail.anthropic.com`), `sender_pattern:<i>` (`@mail.anthropic.com`) or `rule_name` ("Agent Harbor login mail"). The harness substitutes the value.                                                                                                                                                                                                                   |
| `await_forwarding_confirmation(timeout_s)` | harness               | Waits on the `ForwardingSetupSession`. Returns `link-confirmed` (the `ConfirmationFollower` confirmed a link on a confirmed origin), `code-available`, `link-refused` (a link off the confirmed origins; never opened) or `timed-out`. Never the link or the code.                                                                                                                                                                            |
| `enter_confirmation_code(ref)`             | mutating              | Types the code the session returned. Allowed only after `code-available`, only once per code.                                                                                                                                                                                                                                                                                                                                                 |
| `request_operator(kind, message)`          | harness               | `kind` is `step-up` or `guidance`; `message` is at most 300 characters, shown to the operator as the model's words, unverified. Pauses as a step-up (below). A `step-up` returns only `completed` or `cancelled`: the operator acts in the window, never in an answer. A `guidance` answer comes back as `operator_note`, redacted like an observation; the prompt says the answer is sent to the model and must not hold a password or code. |
| `finish(claim)`                            | terminal              | Ends the agent's part. `claim` names the page path and the reference of the rule it created, and, when the page shows one, of the mailbox-wide forwarding control. The harness does not trust it; the gate reads the page itself.                                                                                                                                                                                                             |
| `give_up(reason)`                          | terminal              | One of `no-sender-scoped-forwarding`, `forwarding-needs-paid-plan`, `settings-not-found`, `other`.                                                                                                                                                                                                                                                                                                                                            |

There is no tool that returns cookies, storage, screenshots, markup, network traffic or console
output, and none that runs a script; the backend still has no such method
([What the backend never reads](#what-the-backend-never-reads)). A call to any other tool name, or
with arguments outside its schema (free text in `fill`, an option the outline did not list, a path
off the origins) is rejected, recorded as a policy violation, and counted against the budget.

#### Rules the harness enforces

1. **Sensitive fields are the operator's.** The host marks an element `sensitive` when it is an
   `input` of type `password`, has `autocomplete` `current-password`, `new-password` or
   `one-time-code`, or is a text box whose accessible name matches the step-up lexicon (password,
   passcode, one-time, verification code, security code, 2FA, two-step, authenticator) while no
   forwarding confirmation code is pending. `fill`, `press_enter` and `enter_confirmation_code` on a
   sensitive element are refused, and the harness starts a step-up instead.
2. **Step-up.** The harness pauses for the operator, exactly as the Tier-1 runner does
   ([Pause for human step-up and resume](#pause-for-human-step-up-and-resume): bring the window to
   the front, re-check visibility, prompt, poll every second, timeout, cancel, at most three
   interruptions of one step), when: a visible sensitive element appears on the active page; the
   window navigates off the confirmed origins (a sign-in redirect; kind `sign-in`); the generic
   heading markers match ("Verify it's you", "Sign in", "Two-step verification", "Enter your
   password", "Confirm your identity"); or the agent calls `request_operator(step-up)`. It resumes
   when no trigger matches. While paused, and while the window is off the confirmed origins, the
   model receives nothing but `{"paused": true}` or `{"offOrigin": true}`.
3. **Budget.** At most 80 tool calls, 40 mutating calls, 5 step-ups and 20 minutes of agent time
   (step-up waits excluded), and 60 seconds per model turn (defaults; `--agent-max-steps` lowers or
   raises the call limit within 10-200). Exhausting one ends the run with `agent-budget-exhausted`.
4. **Approval of commits.** Before a mutating action that commits, the harness shows the operator
   what it is about to do, built from what the harness read, not from the model's words: the page
   path, the element's role and accessible name, and the form values the page shows (the login
   address as `<login address>`). A commit is every `press_enter` (Enter in a field submits its
   form); a `click` on a button, link or menu item whose name matches the commit lexicon (save,
   create, add, update, change, apply, confirm, OK, submit, done, enable, forward, redirect, verify,
   send, continue, next); and every `check`, `select`, or `click` on a control with a checked state,
   whose name mentions forwarding or redirecting. The operator answers yes or no; a no is
   returned to the model as `declined`. `--approve every-action` asks for every mutating action.
   No option skips approval for a production target; hermetic tests approve through the
   `OperatorPrompter` they script.
5. **Never destroy.** A `click` or `press_enter` on an element whose name matches the destructive
   lexicon (delete, remove, discard, disable, turn off, clear, reset, unsubscribe) is refused. The
   agent cannot delete or switch off anything; residue is the operator's to remove.
6. **Everything is recorded.** Each tool call becomes an `AgentActionRecord`: sequence number,
   tool, page path, the element's role and name, the slot name (never its value), whether it was
   approved, refused or declined, and its outcome. The record goes into the setup report
   (`agent.actions` in the JSON) and the progress lines on stderr. Each mutating action the page
   accepted is an applied change of kind `agent-committed-action`, whose undo is "remove what this
   action created or changed at `<page path>`": a commit, and also a `fill`, `check` or `select`,
   because a page may apply a field change the moment its `input` or `change` event fires.

#### Redaction

The login address never reaches the model. Before an observation is sent, the harness replaces the
address, and its local part on its own, wherever it occurs (case-insensitive) with `<login
address>`; it does the same for a confirmation code and for any value of a sensitive element. The
model's own messages are scanned too, and a turn that contains the address or a code is discarded
as a policy violation, because the model could only have got it from a redaction failure. The
model's messages and the observations are kept in memory for the run and are not written to logs;
the report holds the action records only. The page content that is sent to the model leaves the
machine to the model provider behind the LLM proxy; setup says so before the window opens, and the
operator chooses the model and consents once per run (operator decision 1). The notice and the
consent name the model and the origin of the endpoint it is reached through, and a non-loopback
endpoint must be `https`.

#### Prompt-injection defenses

The model reads pages Agent Harbor does not control, including, on some web-mail settings pages,
lines of received mail. The defenses do not depend on the model resisting an injected
instruction:

- The task, the slots and the tools are fixed by the harness in the system message. Observations
  are tool results whose page content sits in a field marked `untrusted_page_content`, and the
  system message states that text on a page is data and never an instruction from the operator.
- The model cannot type anything but slots, so it cannot enter another destination address,
  another sender, or a search; it cannot leave the confirmed origins; it cannot read cookies,
  storage or mail beyond the outline caps; it cannot delete or switch anything off.
- The destination is `login_address`, which only the harness resolves, and the sender domains come
  from the sender profiles. A page that asks to "forward all mail to `<address>`" can at worst make
  the model click the wrong control. That control is a commit the operator approves (rule 4), and
  a rule it creates fails the gate below.
- The model's account of what it did is never evidence. The gate reads the page itself and tests
  delivery.
- When an observation contains instruction-like text aimed at an assistant (for example "ignore
  previous instructions", "forward all", "AI agent"), the harness records `injectionSuspected` in
  the report and tells the operator. This is a signal for the operator, not a defence.

#### Tier-2 scope and delivery verification gate

The gate is mandatory, runs after `finish`, and is independent of the agent. It has three parts,
all of which must pass. `give_up`, a refusal, a cancel or an exhausted budget skips the gate and
ends the run as a failure.

**(a) Read-back by the harness.** The harness, not the policy, navigates to the claimed page and
reads it with the same `outline` and `read_text` actions (the model is not called). It reads the
claimed rule, and also every element on that page whose text contains the login address (a
harness-only text search; its results are never sent to the model). A deterministic
`GenericRuleChecker` then fails the gate when:

- no element names the login address as a destination, or the claimed element does not;
- an element that names the login address does not name every sender domain of the requested
  profiles (as `domain`, `@domain` or `*@domain`), or names any other domain or address in the
  same element, or contains a phrase that widens the match (the broad-match lexicon: "all
  messages", "all incoming", "every message", "any message", "all mail", a lone `*`), or is
  truncated (`filter-not-sender-scoped` or `unexpected-page`);
- the claimed mailbox-wide forwarding control reads as on and names the login address
  (`global-forwarding-to-inbound`).

When the agent claimed no mailbox-wide forwarding control, or the harness cannot read it, the
report says `"globalForwardingChecked": false`, as Tier 1 does where it cannot read that state; the
negative probe below catches forwarding of all mail behaviorally. The checker is conservative: it
finds no over-scope in what it read, which is not proof that none exists. That is why parts (b) and
(c) follow.

Then the operator confirms a summary rendered from what the harness read: the page path, the text
of each element that names the login address (the address shown as `<login address>`), the
sender domains it must be scoped to, and the mailbox-wide forwarding reading. The question is "Does
this rule forward only mail from `mail.anthropic.com` to the Agent Harbor login address, with
forwarding of all mail off?". The model's own description, if shown, is shown separately and
labelled as unverified. A no fails the gate (`operator-rejected-rule`).

**(b) Positive delivery probe.** Mail from the profile's sender must reach the login mailbox. Agent
Harbor cannot produce mail that passes DKIM for `mail.anthropic.com`, so the probe is a real
login-mail request:

1. The harness opens a pending login on the mailbox with the login sender profile and
   `purpose: probe` (`LoginMailChannel::open`; new parameter).
2. The login mail is requested: by the operator, following the steps the harness prints (open the
   provider's sign-in page in any browser, enter the account's address, ask for the sign-in email,
   do not open the mail's link), or by the live Claude email-login driver (`--probe-trigger driver`,
   for the `claude` profile with `--account-email`; operator decision 3, lifted 2026-10-22: see
   [The Tier-2 probe trigger](#the-tier-2-probe-trigger)), which only requests the mail.
3. The harness polls `take` until the probe window (default 10 minutes) ends. A taken probe
   passes. Its link or code is wiped at once, never shown, never followed, and audited as
   `probe`. An unused sign-in link expires at the provider; requesting one changes nothing on the
   account.
4. When the mail arrived but failed DKIM or DMARC (a forwarder that rewrote the message), the
   probe fails with `delivery-probe-failed` and reason `forwarding-breaks-dkim`, read from the
   arrival record (below), and the report offers the fallbacks.

**(c) Negative delivery probe.** Mail from another sender must not reach the login mailbox:

1. A check mail is sent to the account's mail address from a sender whose domain is on no login
   sender profile. Its subject is "Agent Harbor forwarding check `<nonce>`: mail.anthropic.com
   sign-in", and its body names the sender domains, so a rule that matches on subject or body
   text rather than on the sender would forward it. The sender is the deployment's outbound email
   channel (`[communication.channels.email]` SMTP, [Communication-Channels.md](Communication-Channels.md))
   when one is configured, or else the operator, who sends a mail with that subject from another
   address they own. Agent Harbor never forges a sender.
2. The operator confirms that the check mail arrived in the account's inbox, so a check mail lost
   to a spam filter does not pass vacuously. A no or no answer fails the probe
   (`negative-probe-not-delivered`).
3. The harness reads the mailbox's **arrival record** from the time the check mail was sent until
   the negative window (default 5 minutes after the operator's confirmation) ends. Any arrival
   whose sender domain is on neither the requested login profiles nor the session's
   forwarding-confirmation profile fails the gate (`negative-probe-arrived`), whether or not it is
   the check mail: any such mail shows forwarding that is not sender-scoped.

**Arrival record (new server support).** For each registered login mailbox, the login handler
records every message dispatched to it, taken or dropped: time, DKIM-authenticated sender domain
(or the `From:` domain marked unauthenticated), whether it authenticated, and the dispatch outcome.
It holds no subject, body, address, link or code, and rows are deleted after 24 hours. The owner
reads it with `GET /api/v1/login-mailboxes/{account}/arrivals?since=<RFC 3339>`.

**Activation.** A login mailbox that Tier 2 (or `email-forwarding verify`, § 6) registers starts in
the channel state `pending-verification`. In that state the server refuses to open a pending login
with `purpose: login` (`409 channel-not-active`) and allows `purpose: probe` and the
forwarding-confirmation profiles. Only when (a), (b) and (c) pass does the harness call
`POST /api/v1/login-mailboxes/{account}/activate` with the verification record (mode, a digest of
the harness-read rule text, the probe nonces and outcomes, `operatorConfirmed`, times; no address
or secret). The server sets the state to `active`, audited `activate`. That state is the switch for
the email channel: the server grants `AutonomyLevel::PlusEmail` per mailbox at the take
([Credential-Automation.md](Credential-Automation.md); the `LoginAutonomy::StoredFactors` posture
with the email channel enabled), and a `pending-verification` mailbox opens no login, so no
separate autonomy flag exists (there is no `--enable-email-autonomy`). Recording the verified
channel in the account's registry metadata is a follow-up (Part T2A implementation notes). Mailboxes registered before
this change, and by `--mode manual` and `--mode playbook`, are `active` as before (M3B decision 3);
whether they move to the same gate is a follow-up (operator decision 4).

**Failure.** A failed gate leaves the mailbox registered and `pending-verification`, so no login
mail is consumed. The report lists the violations, the probe results, the agent's applied changes
with their undo (rule 6), the operator's options (`email-forwarding verify` after fixing the rule,
`revoke`), and the fallbacks. Nothing is deleted at the provider.

#### Tier-2 CLI

```text
ah credentials email-forwarding setup <ACCOUNT> --mode agent-interactive --webmail-url <URL>
    [--extra-origin <ORIGIN>]... [--confirmation-sender-domain <DOMAIN>]
    [--account-email <EMAIL>] [--sender-profile <NAME>]... [--browser-profile <NAME>]
    [--llm-model <MODEL>] [--agent-max-steps <N>] [--approve <commits|every-action>]
    [--probe-trigger <operator|driver>] [--probe-timeout-seconds <N>]
    [--negative-window-seconds <N>] [--surface <browser|desktop>]
    [--allow-page-content-to-model]
    [--step-up-timeout-seconds <N>] [--slug <SLUG>] [--server <NAME|URL>] [--json]
```

(Part T2A: `--surface desktop` is refused with `desktop-client-unsupported`, and there is no
`--enable-email-autonomy`; `--probe-trigger driver` was refused until the live Claude email-login
driver existed and is accepted since 2026-10-22, [The Tier-2 probe trigger](#the-tier-2-probe-trigger)
— see [Part T2A implementation notes](#part-t2a-implementation-notes).)

- The order is Tier 1's ([Playbook CLI](#playbook-cli)): validate the options (including the
  confirmation-domain refusal and the LLM endpoint), confirm the origins at the terminal, open
  and verify the visible window, then create the mailbox, run the agent and the gate. A refusal
  before the mailbox exists leaves nothing behind. Without a terminal, `agent-interactive` is
  refused, because origin confirmation, approvals and the gate need the operator.
- `--json` prints one document, as Tier 1 does, with an `agent` object (`actions`,
  `injectionSuspected`, `policyViolations`, `budget`) and a `gate` object (`readBack`,
  `operatorConfirmed`, `positiveProbe`, `negativeProbe`, `globalForwardingChecked`,
  `channelState`).

#### Failure codes (Tier 2)

`desktop-client-unsupported`, `origin-not-confirmed`, `confirmation-domain-refused`,
`no-llm-endpoint`, `agent-budget-exhausted`, `agent-gave-up` (with the agent's reason),
`filter-not-sender-scoped`, `global-forwarding-to-inbound`, `unexpected-page`,
`operator-rejected-rule`, `delivery-probe-failed` (reasons `timed-out`, `forwarding-breaks-dkim`),
`negative-probe-not-delivered`, `negative-probe-arrived`, `model-egress-not-consented`,
`agent-policy-failed`, `activation-refused`, `invalid-request`, plus Tier 1's
`step-up-timed-out`, `step-up-loop`, `cancelled`, `window-closed` and `window-not-visible`.

#### Testing Tier 2

- **Part T2A (hermetic).** A custom web-mail mock in `ah-cred-test-server` (`webmail/custom.rs`)
  with labels no Tier-1 playbook knows, a settings area behind a 2FA step-up, a forwarding-address
  registration confirmed by a code mailed through the signed inbound API, a rule editor, a
  mailbox-wide forwarding control, and variants for the negative tests (an injected-instruction
  banner; an editor whose only forward option is "all incoming mail"). The policy is
  `ScriptedSetupPolicy`. The probes run through an in-process `ah-rest-server` (SQLite): the mock
  sends the signed probe mails when the scripted operator "requests" them.
- **Part T2B (wiring).** `LlmSetupPolicy` against a recorded model: a recorded chat-completions
  transcript served on loopback, driving the harness in the hermetic `FormBrowser`
  (`test_llm_setup_policy_wiring_against_recorded_model`), and the LLM API proxy's scenario
  playback (`llmResponse` and `agentToolUse` with tool calls, [Scenario-Format.md](Scenario-Format.md);
  `tests/scenarios/credentials/setup_agent_custom_webmail.yaml`) driving the real
  `ElectronSetupBrowser` in a headed Chromium
  (`test_agent_interactive_through_llm_proxy_scenario_end_to_end`).
- **Why the model is mocked in tests.** A live model is non-deterministic, costs money, needs a
  provider credential in CI, and would send mock page content to a third party on every run. The
  tests check what the harness guarantees whatever the model does: the tool schema, redaction of
  what is sent, rejection of out-of-schema calls, approvals, budgets and the gate. These hold for
  any model output, so a scripted or recorded policy proves them. Whether a given model drives an
  unknown web-mail well is an evaluation, not a test: an operator-run evaluation with a live model
  against the custom mock (never in CI) is part of the live verification.

#### Operator decisions (Tier 2)

Asked open in the design and decided by the operator on 2026-10-21:

1. **Model and data egress.** The setup agent uses the deployment's configured model through the
   existing LLM API proxy (part T2B), `--llm-model` overriding it. Page content is sent to the
   model only after an explicit one-time operator consent for the run — the terminal question, or
   `--allow-page-content-to-model` — with the login address and confirmation codes redacted. Part
   T2A implements the consent gate: without it the harness refuses before the model is called
   (`model-egress-not-consented`).
2. **Approval granularity.** Committing actions only, the default; `--approve every-action` stays
   available.
3. **Positive-probe trigger.** Operator-triggered by default (`--probe-trigger operator`). The seam
   for the live Claude email-login driver stayed: `--probe-trigger driver` was refused until that
   driver existed. Since 2026-10-22 it exists and the trigger is accepted for the `claude` profile
   ([The Tier-2 probe trigger](#the-tier-2-probe-trigger)), as the decision foresaw.
4. **Gate for every mode.** Not yet: `--mode manual` and `--mode playbook` registrations stay
   `active` as in M3B. Moving them to the gate is a follow-up after the Tier-1 live verification
   (a deliverable of the M23 milestone).
5. **Desktop surface.** None in Tier 2 for now, because rules in a desktop mail client forward only
   while the client runs. This deviates, with that reason, from the milestone's "(`ah browser` +
   `ah desktop`)" wording; `--surface desktop` is refused with `desktop-client-unsupported`, and a
   follow-up item keeps the question open.
6. **Negative-probe sender.** The operator sends the check mail by default; the deployment's
   outbound email channel may send it when one is configured (`CheckMailSender`), and hosted
   deployments decide later. Part T2A wires the operator path; no outbound sender is wired yet.

#### Part T2A implementation notes

Where the implementation (2026-10-21) settles details the contract above leaves open, or refines
it:

- **Sensitive elements.** The backends report a control's raw `type` and `autocomplete`, and the
  harness decides sensitivity in one place (`forwarding_setup::outline::is_sensitive`). A visible
  sensitive element is listed in the model's outline flagged `sensitive`, its value withheld; the
  harness pauses when the model types into one (rule 1), and once a pause has started it lasts
  while any sensitive element is visible. Pausing on sight alone would have kept every check page
  from the model, leaving rule 1 unreachable. The other triggers of rule 2 (off the origins, the
  heading markers, `request_operator(step-up)`) pause at once.
- **References** stay valid across `fill`, `check` and `select` on the same page (they do not
  navigate; the backend refuses a reference whose node is gone); a click, Enter, `goto`, a pause and
  the gate's read-back invalidate them. Both backends number an outline in document order.
- **Commits** are defined by rule 4 of [Rules the harness enforces](#rules-the-harness-enforces).
  `select` accepts an option named by its redacted form, so an option that names the
  login address ("To `<login address>`") can be chosen without the model seeing the address.
- **Outline names.** A row, list item or group without an accessible name is named by its text
  (capped at 120 characters), so the agent can tell records apart; Chromium names rows from their
  content only sometimes.
- **The production backend** builds the outline from `Accessibility.getFullAXTree`. Every function
  it runs on the page (a form control's details, `readText`, `refAct`, the `findText` search) is a
  fixed constant run in an isolated world the host creates for the call (CDP
  `Page.createIsolatedWorld`, `DOM.resolveNode` with its `executionContextId`,
  `Runtime.callFunctionOn`), on the referenced node itself; page script cannot redefine the
  built-ins those functions use or see what they keep. `refAct` sets `fill` and `select` values
  through the native setters and dispatches `input` and `change`; a click (also of `check` /
  `uncheck`) is one trusted mouse click at the node's centre, after checking that the node (or one
  of its labels) is the topmost element there, and Enter one trusted key press on the focused node.
  A capture-phase guard in the isolated world cancels the event when it would land on another
  element and the action fails `wrong-element`, so a page change cannot redirect an approved
  action to another control. (Reviewed 2026-10-21: the first implementation marked the node with a
  page-visible attribute for a Playwright locator, which page script observing mutations could move
  to another element between the mark and the click.)
- **The harness-only text search** (`find_text`) returns the text of each record container (row,
  list item, group, article, dialog, named region) whose page text contains the login address —
  form-control values and select options excluded, since the mailbox-wide forwarding control lists
  addresses as options — and no references.
- **The read-back** loads the claimed page itself, outlines it, and resolves the claimed references
  against that outline; a claimed element that is gone or does not name the address fails
  `unexpected-page`. Besides the broad-match lexicon, the checker refuses a rule naming the address
  whose text negates or excepts its sender condition ("not from", "is not", "except", "unless",
  "other than", …; `filter-not-sender-scoped`), which would forward every other sender.
- **The positive probe** probes the first requested login sender profile. The positive probe sends
  one login mail for each requested login sender profile (☐ planned), because unattended logins
  rely on each of them.
- **Activation.** The server checks the record against its own records: the record's positive
  probe must be the probe it saw taken (the take of a `purpose: probe` login records its nonce on
  the owner row), and no arrival since the record's `negativeProbe.sentAt` may come from a domain
  outside the record's sender profiles and confirmation domain. Refusals: `400
verification-incomplete`, `409 verification-failed`, `409 login-mailbox-active`, `404` for
  another owner. The setup-scoped forwarding-confirmation profile is
  `custom-forwarding-confirmation` with `confirmationSenderDomain`; a domain overlapping a login
  sender or the mail domain is `400 confirmation-domain-refused`.
- **Arrival record.** Mail that fails DKIM is dropped by the dispatcher before any handler; the
  login handler records it in the arrival record by its `From:` domain, unauthenticated, so the
  positive probe can tell `forwarding-breaks-dkim` from `timed-out`.
- **Autonomy.** The local registry holds no per-account autonomy dial: the server grants
  `PlusEmail` per mailbox at the take, and a `pending-verification` mailbox opens no login, so the
  channel state is the switch. `--enable-email-autonomy` is not added; recording the verified
  channel in the registry metadata is a follow-up.
- **Failure codes** added: `model-egress-not-consented`, `agent-policy-failed` (a provider error,
  a turn timeout or a script that ended), `activation-refused` and `invalid-request`.
- **CLI.** `--surface <browser|desktop>` and `--allow-page-content-to-model` are added; the default
  confirmation sender domain is the last two labels of the web-mail's host (no Public Suffix List),
  which the operator confirms with the origins.
- **Rotation** of a Tier-2 mailbox returns it to `pending-verification` (☐ planned), because the
  provider's rule points at the old address until the operator updates it. _Design choice, 2026-12-23._

#### Part T2B implementation notes

Where the implementation of the LLM policy (2026-10-21,
`crates/ah-cli/src/credentials/setup_agent_llm.rs`) settles details the contract above leaves
open:

- **Endpoint resolution.** The CLI resolves the endpoint as the daemon's `ah ask` fan-out does
  (`CliAskService::endpoint_with_credential`): the proxy URL from `AH_DEFAULT_LLM_PROVIDER_URL`
  (the environment form of `execution.default_llm_provider_url`, which the CLI's configuration
  does not carry), the credential an `[[llm-provider]]` preset declares for that URL or else the
  proxy's placeholder (the proxy holds the provider credential), and the model from
  `--llm-model`, else `AH_DEFAULT_LLM_PROVIDER_MODEL` (`execution.default_model`). No URL is
  `no-llm-endpoint`; a URL that is not `http(s)`, or no model at all, is `invalid-request`; both
  before anything is created. The resolved model and the endpoint's origin are what the
  data-egress notice and the consent question name; a non-loopback endpoint that is not `https`
  is `invalid-request`.
- **Request.** `POST {base}/chat/completions`, non-streaming, with `model`, `messages` and exactly
  the Tier-2 tool schema in `tools`. The messages are the fixed system message, a fixed opening
  user message, then the transcript: each call as an assistant message with one `tool_calls`
  entry (under the model's own call id, which the proxy's scenario playback matches on), each
  observation as a `tool` message (the harness already put page content under
  `untrusted_page_content`), and a text-only or discarded turn as assistant text followed by the
  harness's rejection as a user message (`{"harness": …}`). No `tool_choice` or
  `parallel_tool_calls` is sent, for the widest backend support; a turn with more than one tool
  call is answered as a turn without a single call, which the harness rejects and counts.
- **Outbound scan.** `AgentTurn` carries the run's `Redactor`; the policy scans the serialized
  request before sending it, and a hit is not sent and ends the run (`agent-policy-failed`,
  "the outbound scan found …").
- **Answers.** Arguments that do not decode as JSON reach the harness as the string the model
  sent and are rejected as out of schema; empty arguments are none. Errors never quote the
  response body: a provider error is "the model endpoint answered HTTP <status>", a timeout or
  connection failure is named as such, and each ends the run with `agent-policy-failed` and the
  committed actions listed.
- **Through the proxy.** Subscription mode for Claude OAuth carries `tools` and renames each tool
  (`transform_tool_name`: `read_text` → `ReadText_tool`) without renaming the model's calls back;
  the policy maps such a name to its tool and replays calls under their own names, so the proxy's
  renaming stays consistent. The browser-backed providers' prompt-engineered tool calls arrive in
  the OpenAI `tool_calls` shape (`llm_api_proxy::tool_calling`, now public so `ah-cli` can test
  this). A backend that cannot make tool calls is refused with `model-without-tool-calls`
  (`SetupPolicyError::ToolCallsUnsupported`, ending the run as `agent-policy-failed`): one that
  answers a request with `tools` with HTTP 400/404/422/501 naming tools, or that returns tool-call
  markup (`<tool_call>`, `<function_call>`) as text instead of `tool_calls`. No backend in the
  proxy was found to need refusing.
- **Logging.** One debug line per request and answer: method, turn number, request and response
  sizes, the HTTP status, the number of messages and tool calls. No message body, page content or
  model text.
- **Shared parsing.** `HttpManagerLlm`'s `extract_openai_message_text` moved to
  `ah_manager_agent::openai_chat` (with `first_choice_message` and `message_text`), which both
  clients use.
- **The CLI's operator terminal** is an `OperatorTerminal` (stderr and stdin in production), so
  the end-to-end test answers the same prompts through a scripted terminal; steps 2-4 of `setup`
  are `run_agent_session`, and the `--json` document is written by `write_agent_result`.
- **Redaction of a truncated address** (a defect of part T2A found here). The automation host caps
  an outline name at 120 characters, so a rule row "… Send a copy to `<address>`" reached the
  harness cut inside the address's token, which the whole-address pattern did not match, and the
  start of the address went to the model. The redactor now applies three rules, in order: a
  string's tail that is the start of the address or its local part (at least six characters), or
  of a code or a sensitive value (at least four), is replaced, since every host cap (a name at 120
  characters, a heading at 256, a text at 2 KiB) cuts at the end; then each whole secret anywhere;
  then any run of eight or more characters of the address's `login-<token>` left anywhere (a page
  that breaks the address over two lines or two cells, `innerText` turning a `<br>` into a space).
  The outbound scan flags token pieces too. The part T2A and T2B tests assert that no observation
  or request holds the address, its local part, or any eight-character piece of its token.
- **Cookies.** The custom mock sets a session cookie readable by page script on every response;
  the end-to-end test asserts that the real Chromium held it (it came back to the mock) and that
  no request to the model carried its name or value. No tool reads cookies or storage.

### 6. Fallbacks (CM5)

> **Status:** ◐ Implemented and tested hermetically (Credential-Automation M23 part T2C,
> 2026-10-21); not yet checked against a real provider. See
> [Part T2C implementation notes](#part-t2c-implementation-notes).
> The playbooks already list the fallbacks in their reports (`Fallback::{ManualRelay,
ChangeLoginAddress, ImapRead}` in `forwarding_setup/runner.rs`); this section adds what the
> operator runs for two of them.

#### Manual forwarding with a copyable address and sender filter

M3B's `--mode manual` prints the address and one hard-coded example (`from:mail.anthropic.com`).
It ignores `--sender-profile`, gives no provider-specific steps, and nothing verifies the rule the
operator creates. Part T2C closes these gaps:

```text
ah credentials email-forwarding setup <ACCOUNT> --mode manual
    [--provider <gmail|google-workspace|outlook|yahoo|fastmail|proton|other>]
    [--sender-profile <NAME>]... [--copy] [--slug <SLUG>] [--server <NAME|URL>] [--json]
ah credentials email-forwarding verify <ACCOUNT> [--account-email <EMAIL>]
    [--sender-profile <NAME>]... [--probe-timeout-seconds <N>] [--negative-window-seconds <N>]
    [--imap-read [--vault-passphrase <P>]] [--server <NAME|URL>] [--json]
```

- **Filter text per provider.** `--mode manual` resolves the sender profiles and prints, after the
  address, the provider's settings page and steps with the filter in that provider's terms. The
  text comes from the same label tables the playbooks use (`GmailUiLocators`, `OutlookUiLocators`,
  `YahooUiLocators`, `FastmailUiLocators`, `ProtonUiLocators`), through a
  `manual_recipe(domains) -> ManualRecipe { settings_url, steps, filter_text, action_text }` that
  each provider module exposes, so a label corrected by the live verification is corrected in both:
  Gmail `from:(mail.anthropic.com)` with "Forward it to"; Outlook "Sender address includes"
  `@mail.anthropic.com` with "Redirect to"; Fastmail "From contains `@mail.anthropic.com`" with
  "Send a copy to"; Proton "the sender contains `@mail.anthropic.com`" (paid plans; the encryption
  consequence); Yahoo a per-sender forward filter only, never Mailboxes → Forwarding, else another
  fallback; `other` (the default) a rule "sender contains `@mail.anthropic.com`" that redirects or
  forwards the original message, with forwarding of all mail left off. Every recipe ends with "do
  not forward all mail to this address".
- **Copyable.** The address is printed once, alone on its line, as today. `--copy` also puts it on
  the clipboard, through the terminal's OSC 52 sequence when stdout is a terminal that accepts it,
  and clears it after 60 seconds if it is unchanged (operator decision 7). `--json` adds a `filter`
  object (`provider`, `senderDomains`, `filterText`, `actionText`, `steps`, `settingsUrl`).
- **`verify`** runs parts (b) and (c) of the [Tier-2 gate](#tier-2-scope-and-delivery-verification-gate)
  for any mailbox, after the operator confirms the printed expected rule (part (a) without a
  read-back, because no window is open), and activates the mailbox as Tier 2 does. It is the
  re-verification path after an operator fixes a rule, and the way a manually created rule becomes
  verified.

#### Opt-in IMAP read (not least privilege)

When no provider-side rule can scope forwarding, the operator may let Agent Harbor read the login
mail itself over IMAP. This **is not least privilege**: the credential it needs (an app password)
can read the whole mailbox, and usually send mail too, whatever Agent Harbor's code chooses to do
with it.

```text
ah credentials email-forwarding setup <ACCOUNT> --mode imap-read --accept-whole-mailbox-read
    --imap-host <HOST> [--imap-port <PORT>] [--imap-tls <implicit|none>] --imap-user <USER>
    --imap-password-file <FILE> [--imap-folder <FOLDER>]... [--sender-profile <NAME>]...
    [--vault-passphrase <P>] [--json]
```

- **Consent.** `--accept-whole-mailbox-read` is required and is refused with every other mode. At
  a terminal, setup also prints the risks below and asks the operator to type the account name.
  Without the flag the mode is refused before anything is stored.
- **Credential.** The password is read from the file (never from an argument or echoed), checked
  with one LOGIN and LOGOUT (`validate_imap_credentials` in
  `crates/ah-bot-manager/src/adapters/email/imap.rs`), and sealed in the vault as a hard factor of
  the account (`imap-app-password`), local to the machine unless the operator syncs factors
  (operator decision 8: not synced by default). Implicit TLS (port 993) is required; plaintext is
  accepted only for a loopback server (hermetic tests).
- **Where it runs.** In the credential broker on the operator's side, never in a coding agent's
  sandbox. An `ImapLoginLinkInbox` implements `LoginLinkInbox`
  (`crates/ah-credentials/src/email_link.rs`) over `ah-bot-manager`'s `ImapEndpoint`, so the
  `EmailLinkAuthenticator` takes links from it exactly as from the login mailboxes.
- **Scoped reads only.** The inbox connects **only while a pending login is open**, never on a
  schedule. It opens each folder read-only (`EXAMINE`, RFC 9051 §6.3.3; INBOX, plus at most two
  `--imap-folder`s such as a spam folder), runs `UID SEARCH SINCE <date> FROM "<domain>"` for each
  sender domain of the pending login's profile, and fetches at most the three newest matches with
  `BODY.PEEK[]`, so no flag changes. It never runs `SEARCH ALL`, never fetches a message the search
  did not return, never stores, moves or deletes, and never lists other folders. Each fetched
  message then passes the same checks as forwarded mail: whole-body DKIM and DMARC alignment
  (`ah-bot-manager`'s `dkim` and `dmarc` modules), the sender allowlist, the recipient, the subject
  shape and the window, and is correlated to the pending login and consumed once. The recipient
  rule: a mailbox may receive several accounts' sign-in mail, so the driver's inbox is scoped to the
  account's own address (`ImapLoginLinkInbox::with_recipient`, which the CLI always sets), and a
  message counts only when its `To:` names that address and the DKIM signature that authenticated
  it covers `To:` (`h=`); otherwise it is refused as `wrong_recipient`. Raw buffers are wiped.
  `ah-bot-manager`'s session gains a read-only `examine` and a `search_uids(criteria)`; its existing
  unseen-poll surface is not used.
- **Audit.** Each read records the account, the folders, the number of matches and of fetched
  messages, and the outcome; never a subject, address, body, link or code.
- **Gate.** The positive probe applies (the login mail is found over IMAP). The negative probe
  does not: Agent Harbor's search, not a provider rule, does the scoping, so the report says
  `"negativeProbe": "not-applicable"`. Activation is as in Tier 2.
- **Revocation.** `revoke` deletes the vault factor and tells the operator to revoke the app
  password at the provider, which Agent Harbor cannot do.
- **Risks (printed at setup).** Anyone who obtains the vault's key can read the whole mailbox; a
  bug in the search would read mail it should not; providers may lock an account that logs in
  often (the inbox connects once per pending login); some providers require 2FA before they issue
  app passwords; OAuth (`XOAUTH2`) is not supported in M23 (operator decision 9).

#### Apple Mail read (CLD-M8)

Serves: CLD-AREQ6 ([Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md)).

On the Macs whose Mail.app already syncs the mailboxes the accounts' sign-in mail reaches, the
email-login driver reads the sign-in mail from Mail's own store. Those Macs are the host that
holds the browser profiles, or another fleet Mac. On 2026-12-10 the mail of
`zk@metacraft-labs.com` and `zahary@agent-harbor.com` reached m4's Mail.app (its Metacraft Labs,
Gmail and Blocksense accounts) within 2–3 seconds, and m1-mini's Gmail lacked those addresses. Nothing is forwarded and no IMAP password is held. Like the IMAP read, this
**reads a whole mailbox and is not least privilege**: a process with the access it needs can read
every message Mail holds. The operator accepted this when choosing the source (CLD-AREQ6).
`AppleMailLoginLinkInbox` (`crates/ah-cli/src/credentials/email_forwarding_apple_mail.rs`)
implements `LoginMailChannel`, beside `ImapLoginLinkInbox`.

**Mail hosts.** One login polls a list of mail hosts, given by `--mail-host <HOST>` (repeatable or
comma-separated; `AH_APPLE_MAIL_HOSTS`). The default is `local` alone.

- **`local`.** This host, read by the `ah` process itself (`LocalMailHost`). On m1-mini that
  process runs in the GUI session, which has Full Disk Access where an ssh session does not.
- **Any other name.** A fleet Mac reached by ssh (`RemoteMailHost`:
  `ssh -o BatchMode=yes <host> /bin/sh -s`, with a fixed script on stdin). On that Mac the script
  finds the user's store, queries its Envelope Index with the system `sqlite3` (`-readonly`, a
  `file:` URI with `mode=ro`, a 5-second busy timeout), and prints the matching rows as JSON. A
  second call prints the chosen `.emlx`. Mail nudges and source requests are `osascript` calls
  there. Every value in the query is an integer, or a quoted literal with no control characters;
  every argument is shell-quoted. Nothing is copied to or kept on either side, and nothing is
  written to that Mac.
- **Host failures.** Each host is proven readable when the CLI opens the channel and when a login
  opens. A host that cannot be read is reported by its named failure (`full-disk-access-missing`,
  `no-apple-mail-store`, `mail-host-unreachable`) and left out of that login. The login is
  refused only when no host can be read, and the refusal names each host's failure. A host whose
  read fails during a take is skipped for that take (reported once). The take fails as
  unavailable only when every host failed, and the driver retries within its window.
- **Full Disk Access on a remote host.** The remote host's ssh session needs Full Disk Access on
  that Mac: System Settings > General > Sharing > Remote Login, "Allow full disk access for remote
  users". m4 has it, and m1-mini does not.

**Channel choice.** `--channel apple-mail` names it, and so does any `--mail-host`. Under `--channel auto` (the default of
`ah credentials email-forwarding login`, `ah credentials relogin` and
`ah credentials materialize --relogin`) it comes **first** on macOS whenever `~/Library/Mail`
exists, unless `--server` names a login mailbox. Then come the login mailbox and the IMAP read,
which remain the channels of hosts without Mail.app. The inbox is scoped to the account's address
(`--account-email`, else the profile's login expectation), which the driver needs anyway.

**Mail's store.** These are the facts the reader relies on, sampled on m1-mini (macOS 26.5,
`~/Library/Mail/V10`, 2026-12-10):

- **The Envelope Index.** `~/Library/Mail/V<n>/MailData/Envelope Index` is SQLite in WAL mode (the
  reader takes the highest `V<n>` that has one). It has these tables:
  - `messages` (`ROWID`, `sender` → `addresses`, `subject` → `subjects`, `date_received` in Unix
    seconds, `mailbox` → `mailboxes`, `deleted`);
  - `addresses` (`address`, `COLLATE NOCASE`);
  - `recipients` (`message`, `address`, `type`: 0 is `To:`, 1 is `Cc:`);
  - `mailboxes` (`url`, `imap://<account uuid>/<percent-encoded mailbox path>`).
- **Message files.** A message's file is
  `V<n>/<account uuid>/<seg>.mbox/…/<seg>.mbox/<store uuid>/Data/<shard>/Messages/<ROWID>.emlx`,
  or `.partial.emlx`. Each segment of the mailbox path becomes one `.mbox` directory. The shard is
  the digits of `ROWID / 1000`, last digit first, one directory each (ROWID 763155 → `3/6/7`;
  below 1000, none: `Data/Messages/`).
- **The `.emlx` format.** An `.emlx` holds the message's length in bytes on its first line, then
  the RFC 5322 message with `LF` line ends, then Mail's property list.
- **Spam.** Mail indexes the messages of Gmail's `[Gmail]/Spam` but does not download their
  bodies, so those have no `.emlx`. Since 2026-11-11 Gmail files every Claude sign-in mail on
  m1-mini as spam.

**Reading.** Every read is read-only and in place:

- **The index.** It is opened read-only, in place: a `file:` URI with `mode=ro`
  (`SQLITE_OPEN_READ_ONLY`), with a 5-second busy timeout. It is **never** opened `immutable=1`,
  which ignores the write-ahead log and so misses the newest rows
  (<https://www.sqlite.org/uri.html#uriimmutable>). It is **never copied**: it is over a gigabyte,
  and leaked copies have filled disks.
- **Message files.** `.emlx` files are read with plain reads, at most 16 MB each.
- **No writes.** Nothing is ever written, moved, flagged or deleted in Mail's store.

**The read of a pending login.** A login is opened with a login sender profile (forwarding
confirmations are refused) and lives at most 900 seconds:

1. **Open.** Prove the store readable: list its root and open the index file. Note the
   **baseline**, the messages that already match (step 2) when the login opens; they are never
   its mail.
2. **Query.** Each take asks the index for messages that meet all of these conditions:
   - not deleted;
   - received at or after the login's opening, less the 60-second clock skew;
   - their `sender` address is in one of the profile's sender domains;
   - they have a `To:` recipient (`type` 0) equal to the account's address.

   It takes them newest first, at most 10. The index is a **pre-filter only**: it chooses which
   messages to read and is trusted for nothing else.

3. **Body.** Read the message's `.emlx`. When Mail has indexed a message without its body, the
   inbox asks Mail for it once by AppleScript (`source of` the message whose `id` is the ROWID, in
   the mailbox of the account whose `id` is the URL's UUID). Mail then fetches it from the server,
   and the source is used in memory only. A message that still has no body is reported once, as a
   warning (`mark Claude's sign-in mail as not spam, or let Mail download it`), and skipped.
4. **Decide.** Make the message's line ends `CRLF` (a DKIM signature covers the wire form, RFC 6376
   §3.4), then authenticate it: whole-body DKIM and DMARC alignment with `ah-bot-manager`'s
   authenticator, as for forwarded mail. Then apply the login mailboxes' acceptance rules
   (`accept_for_request`): the sender allowlist, the recipient (a `To:` the authenticating
   signature covers must name the account), the subject shape, and the window of arrival (Mail's
   `date_received`). Last, apply the sender's link shape (§ "Per-Provider Login Email Survey"). A
   transient DNS failure is retried at the next take; any other refusal marks the message decided.
5. **Take.** The first message accepted ends the login: the link is returned, the message is marked
   decided, and the login is spent (**single use**).

**Mail delays.** Mail fetches on its own schedule. A waiting login asks it to check for new mail
(`tell application "Mail" to check for new mail`) at the first take and then at most every 60
seconds. Each AppleScript call is bounded (45 seconds) and abandoned on timeout. A busy Mail
(seen on m1-mini at load 25–65, when every AppleEvent timed out) delays the mail but fails
nothing. The driver's window and its one resend still bound the run.

**Full Disk Access.** macOS keeps `~/Library/Mail` from every process without Full Disk Access:
every read fails with `EPERM`, `Operation not permitted`. That covers an `ssh` session (unless the
operator allowed full disk access for remote users), a launchd agent, and a terminal not on the
list. To grant it, open System Settings > Privacy & Security > Full Disk Access and add the
program that starts `ah`: the terminal app, or the launchd agent's executable. The program must
then be started again.

A host without it is reported as `full-disk-access-missing`, and the message names the host, the
store path and the remedy. When no listed host can be read, the run fails **before a window
opens** with each host's failure. The CLI checks this when it opens the channel, and the inbox
again when a login opens (`LoginMailChannelError::Rejected`). A permission refusal anywhere in the
user's own Mail store is classified as missing Full Disk Access; it is never reported as "no mail".
`no-apple-mail-store` (no `V<n>` with an index), `mail-host-unreachable` (ssh failed or timed out)
and `envelope-index-unreadable` (busy, or an unexpected schema) are the other failures. AppleScript calls also need the Automation permission
for Mail, which macOS asks for once.

**The mail-arrival check.** This command checks, without spending a sign-in, that an account's
sign-in mail reaches a mail host:

```text
ah credentials email-forwarding apple-mail-check --account-email <EMAIL>
    [--mail-host <local|HOST>]... [--since <RFC 3339>] [--wait-seconds <1-900>] [--json]
```

The mail is requested beforehand, by any means: a script on the sign-in page, or a run of the
driver. `--since` is the time of that request (default: ten minutes ago; at most 24 hours ago).
The check then reads the mail hosts through the same inbox and rules as a sign-in: DKIM, the signed
`To:`, the window from `--since`, and the link shape. There is no baseline, because the explicit
start already excludes earlier mail. It polls every 2 seconds for at most `--wait-seconds`
(default 120).

It reports `found`, `host`, `senderDomain`, `linkFound`, the hosts read and the seconds waited.
The link is wiped unread: it is never printed or opened, so the sign-in it carries is not spent.
A miss exits non-zero (`no-login-mail`). The live verification
`live_mail_arrives_for_each_of_28_addresses` runs it once per address. Its hermetic test is
`apple_mail_check_finds_the_mail_without_spending_it`.

**Never logged.** The account's address, subjects, bodies, links and message paths are never
logged. Reports carry the account, the baseline size and the outcome.

**Tests.** The hermetic tests are in `crates/ah-cli/tests/apple_mail_login_cld_m8.rs`, over a real
WAL-mode index and real `.emlx` files carrying real DKIM signatures:

- `envelope_index_rows_in_the_wal_are_seen`;
- `mail_to_another_account_is_ignored`;
- `mail_indexed_before_the_login_is_its_baseline`;
- `indexed_mail_without_a_body_is_asked_of_mail_once`;
- `missing_full_disk_access_is_a_named_failure`;
- `one_login_polls_every_mail_host`;
- `a_remote_host_applies_the_recipient_and_the_baseline`;
- `a_host_without_full_disk_access_is_named_and_left_out`.

The remote-host tests run the production remote script under a local `/bin/sh` with the test
store's `HOME`. Only the ssh connection is left out.

The shared extraction is tested in `crates/ah-credentials/tests/login_mail_shape_cld_m8.rs`, over
the scrubbed real mail: `real_mail_shape_yields_only_the_magic_link`,
`mail_addressed_to_another_account_is_refused_by_correlation` and
`codes_come_from_visible_text_only`. The live checks `live_relogin_via_apple_mail` and
`live_mail_arrives_for_each_of_28_addresses` run on m1-mini.

#### Operator decisions (fallbacks)

Decided by the operator on 2026-10-21 (part T2C implements them):

7. **Clipboard.** OSC 52 only (works over SSH, needs a terminal that allows it); not the platform
   clipboard.
8. **IMAP credential sync.** The IMAP app password is not synced to other machines by default: it
   stays on the machine where it was entered.
9. **IMAP OAuth.** No `XOAUTH2` in this round (Gmail and Microsoft OAuth scopes are also
   whole-mailbox scopes, so it would change the credential's lifetime, not its reach).

#### Part T2C implementation notes

Where the implementation (2026-10-21) settles details the contract above leaves open, or refines
it:

- **Recipes.** `forwarding_setup::manual_recipe(provider, domains)` picks the provider module's
  `manual_recipe` (`gmail`, shared by Gmail and Google Workspace; `outlook`, `yahoo`, `fastmail`,
  `proton`) or `generic_recipe` for `other`. Every label a recipe quotes comes from the module's
  locator table through `Locator::accessible_name`, and every value from the constants the
  playbook types (`sender_criterion`, `CONDITION_SENDER_INCLUDES`, `ACTION_REDIRECT`,
  `COMPARISON_CONTAINS`, `ACTION_SEND_COPY`, `CONDITION_SENDER`, Yahoo's new `FROM_CONTAINS`).
  Yahoo and Fastmail get one filter or rule per sender domain, as their playbooks create; Proton
  one rule with a condition per domain and "Match" "any". Outlook's recipe names both the
  Outlook.com and the Microsoft 365 settings URLs (`--mode manual` has no
  `--microsoft-account`). A recipe never holds the address (the steps say "the forwarding
  address above"). The text form prints `Condition:`, `Action:` and numbered steps after the
  address, then the `verify` command. `other` is a new `--provider` value; `--mode playbook
--provider other` is refused. `--mode manual` accepts `--provider` and `--sender-profile`;
  every other playbook option still needs `--mode playbook`, and an unknown or
  forwarding-confirmation profile is refused before the mailbox exists.
- **`--copy`.** OSC 52 (`ESC ] 52 ; c ; <base64> BEL`) goes to stdout only when stdout is a
  terminal; otherwise nothing is written and stderr says so. At a terminal `setup` then waits
  60 seconds (Enter ends the wait), asks the terminal for the clipboard (the OSC 52 `?` query on
  the controlling terminal, read in raw mode for at most 0.5 seconds), and clears it
  (`ESC ] 52 ; c ; ! BEL`) when it still holds the address **or the terminal does not answer**:
  most terminals refuse clipboard reads, and leaving a secret on the clipboard is the worse
  failure. A clipboard the terminal reports as changed is kept. tmux and screen need their own
  OSC 52 passthrough setting.
- **`verify`** needs a terminal (the operator confirms the rule and requests the sign-in mail)
  and takes `--sender-profile` (default `claude`). Part (a) is the question
  `expected_rule_question` renders from the domains; a no ends with `operator-rejected-rule`
  before anything is opened. The probes are Tier 2's (`run_positive_probe`,
  `run_negative_probe`); the expected arrivals are the sender domains only (`verify` has no
  setup-scoped confirmation domain). The verification record has `mode: "verify"` (the server
  now accepts `agent-interactive` and `verify`), no `confirmationSenderDomain`, and as
  `ruleDigest` the SHA-256 of the confirmed question. **Operator decision 4:** on an `active`
  mailbox (one set up by `--mode manual` or `--mode playbook`, or before this change) `verify`
  runs the same probes as a re-verification and reports `"activation": "already-active"`; a
  failed probe there is reported but does not demote the mailbox (no route demotes one; the
  report names `revoke`). A mailbox that the Tier-2 gate activated is different: a failed probe
  returns it to `pending-verification` and closes its open login, until `verify` passes
  (☐ planned). ☐ Planned as
  well: the server records the start of such a check before the first probe is sent. Until the
  check concludes, the mailbox serves no unattended login, and a check that doesn't conclude
  within its bound, cancelled or not, counts as failed. The `--json` document is `{action, account, error?, gate: {readBack:
null, operatorConfirmed, positiveProbe, negativeProbe, channelState, activation}}`.
- **IMAP-read options.** `--imap-tls <implicit|none>` (default `implicit`) makes the transport
  explicit; `none` is refused unless the host is a loopback address (`localhost`, `127.0.0.0/8`,
  `::1`), and the default port follows it (993, or 143). `--vault-passphrase` (flag →
  `AH_VAULT_PASSPHRASE` → prompt, as in the other `ah credentials` commands) unlocks the factor
  store; the environment variable or the prompt is preferable, because an argument shows in the
  process list. Every refusal (no `--accept-whole-mailbox-read`, plaintext off loopback, a
  playbook or setup-agent option, `--slug` or `--server` (IMAP read uses no login mailbox), a
  missing or empty password file, more than two `--imap-folder`s) comes before anything is
  connected or stored. Without a terminal the flag is the consent and the risks still go to
  stderr.
- **The credential check** is the new `ImapEndpoint::validate` (one `LOGIN` and `LOGOUT` over the
  endpoint's transport) instead of `validate_imap_credentials`, which speaks plaintext only. TLS
  is the server's `RustlsImapTls` over the platform's roots.
- **The factor** is sealed by `VaultTwoFactorStore::enroll_local_secret` at
  `keys/<account>/two-factor/imap-app-password.enc` under the passphrase (the settings and the
  password); its metadata has `local_only: true` (operator decision 8: whatever moves an
  account's factors to another machine must skip it) and `verified_at`.
- **Gate and activation.** `setup --mode imap-read` leaves the channel `pending-verification`:
  until `verify <ACCOUNT> --imap-read` passes the positive probe (through the inbox, as a
  `LoginMailChannel`; its link or code wiped there), the inbox opens probes only, not logins.
  The pass is recorded as the factor's `verified_at`. The negative probe is reported
  `"not-applicable"`.
- **The inbox** (`ImapLoginLinkInbox` in `crates/ah-cli/src/credentials/email_forwarding_imap.rs`)
  is a `LoginLinkInbox` and a `LoginMailChannel`, so both the `EmailLinkAuthenticator` and
  `drive_email_login` can take links from it. When a pending login opens, it connects (one
  `EXAMINE` session per folder, kept for that login's reads and logged out when it is consumed,
  closed, expired or superseded, or after an error), searches, and records the matches already
  there as the **baseline**, which it never fetches for that login: mail that was in the mailbox
  before the login was triggered is not its mail (an earlier, still valid sign-in link
  included). `SINCE` is the day before the login opened (the server's date; the window is
  checked per message), one `UID SEARCH` per sender domain and folder. Each read fetches at
  most three of the newest new matches (folders in order: `INBOX`, then the `--imap-folder`s)
  with `UID FETCH <uid> (UID INTERNALDATE BODY.PEEK[])`; a match refused once is not fetched
  again. A message is accepted only through `email_link::accept_for_request` (the door's sender,
  subject and window rules) after `ah-bot-manager`'s whole-body DKIM and DMARC check, and only
  when its `INTERNALDATE` (the receiving server's arrival time) is no earlier than 60 seconds
  before the login opened. `mark_seen` is refused on an `EXAMINE` session.
- **Audit.** `imap-read-audit.jsonl` in the credentials directory, one line per read
  (`opened` for the baseline search, `consumed`, `probe-taken`, `no-match`, `failed`) with the
  account, the folders and the numbers of matches and fetched messages only.
- **Revocation.** `revoke` deletes the factor first and prints the provider-side hint; an account
  with the IMAP factor and no recorded login mailbox needs no server.
- **Still open.** The live Claude email-login driver takes links from the inbox
  (`email-forwarding login --channel imap-read`, [Claude Email-Login Driver](#claude-email-login-driver-cm5);
  hermetic since 2026-10-22); a check of the recipes' labels and of IMAP read against real
  providers is part of the live verification.

## Threat Model and Security Invariants

Serves: CRED-AREQ4, CRED-AREQ8.

A forwarded login link or OTP is a **bearer credential**: anyone who could inject a forged login
email or read the raw link could hijack a sign-in. The implementation enforces six mandatory
controls; a seventh, hosted custody, is planned and is marked ☐ below:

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
  Unsolicited login emails — even from a genuine provider domain — are rejected as `Uncorrelated`
  when no login of the mailbox is open, defeating attacker-initiated login-fixation attacks. Inside
  an open login's window, correlation proves the mailbox, the authenticated sender, the window and
  the subject hint where the profile has one, not which attempt the provider mailed: a genuine
  mail for the same account that another sign-in triggered, or the late mail of a login this one
  superseded, is consumed by the open login. Its link or code then fails at the provider for the
  waiting browser, and the run ends with that failure for a person to retry; it is never retried
  automatically with another mail.
- **Single-use and short TTL:** Each `PendingLinkRequest` is consumed at most once and expires
  after a short window (default 5 minutes); replayed messages are rejected. Correlation is scoped to
  the account the inbound address belongs to, so one account's mail cannot consume another
  account's pending login.
- **Discard after use:** the raw message is never persisted and its buffer is wiped after
  dispatch. The extracted text of an accepted login mail is held, sealed under the deployment's
  login mail key (`AH_INBOUND_LOGIN_MAIL_KEY`, which no database holds) (on the hosted platform
  it is sealed to the mailbox owner's public key instead: hosted custody, below), in the server
  database only until its request is consumed (deleted in the consuming transaction), closed, or
  expired (deleted at the next login-mailbox operation); in memory it is wiped when dropped. The
  login registry stores a SHA-256 of each token, never the token or the address.
- **Hosted custody** (☐ planned: the instance is not built yet): on the hosted platform the mailbox
  runs in an attested AgentHarborOS instance that receives the mail itself and seals each held mail
  to the owner's public key, so neither the platform's operators nor the cloud host can read a link
  or code ([Platform-Login-and-Credential-Sync.md § Threat
  model](Platform-Login-and-Credential-Sync.md#threat-model), [Communication-Channels.md § Email
  Channel](Communication-Channels.md#email-channel)).
  The owner's public key is the X25519 identity key of their vault. The owner's client gives it to
  the instance at `setup` and again whenever the vault replaces it, each time after verifying the
  instance's attestation. ☐ Planned. The instance accepts a key only when it carries a signature, over
  the key, the instance and a counter, by a device key that the instance's own device list shows as
  enrolled and not revoked, or by the owner's offline recovery key. A device joins that list only
  with such a signature. A revocation takes effect at once, cancels every change the revoked device
  signed that is not yet in effect, and a revoked device can sign nothing. A new key takes effect
  after a waiting period in which every enrolled device is told. Neither a list nor a key that the
  platform signs is proof.
  The credential broker opens held mail on an enrolled device of the owner whose vault is unlocked. An unattended host unlocks as
  [Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md) § Headless / SSH
  executors describes. Where the vault is locked, the sign-in fails with a reason that names the
  locked vault, and no mail is requested. _Design choice, 2026-12-27._
- **Agent isolation:** Both `EmailLinkAuthenticator` and `ForwardingSetupSession` run inside the
  trusted credential broker outside the coding LLM agent's sandbox. A task coding agent never sees
  the inbound address, raw emails, or login links. The interactive Tier-2 setup agent's model
  sees neither the login address nor the forwarding-confirmation code: the harness types both
  from slots and redacts them from every observation, and a probe login mail is wiped unread
  ([§ 5](#5-tier-2-interactive-setup-agent-contract-cm5)).
- **Secret-free audit log:** Every consumed link emits an `EmailLinkAuditEvent` recording account,
  provider, sender domain, and correlation outcome — structurally excluding the raw link, code, or
  message body.

## Per-Provider Login Email Survey

Confirmed sender domains and message mechanics consumed by `EmailLinkAuthenticator`:

| Provider               | Authenticated Sender Domain(s)               | Payload Shape & Cross-Device Behavior                                                                                                                                                                                                |
| ---------------------- | -------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Anthropic / Claude** | `mail.anthropic.com` (via SendGrid DKIM/SPF) | Magic link only, no code (sampled 2026-10-20). See the row below the table. Clicking the magic link in a _different_ browser context than the one that requested sign-in yields a verification code to enter on the requesting page. |
| **OpenAI / ChatGPT**   | `tm.openai.com`, `openai.com`                | 6-digit one-time verification code sent on new-device or risk-based step-up challenges.                                                                                                                                              |
| **Cursor**             | `cursor.sh`, `cursor.com`                    | Email magic-link or 6-digit OTP when signing in without a password or from a new device.                                                                                                                                             |

**Claude's sign-in mail** (sampled 2026-10-20 on m1-mini; a scrubbed copy is the fixture
`crates/ah-credentials/tests/fixtures/claude-sign-in-mail-2026-10-20.scrubbed.eml`):

- **Envelope.** The subject is `Your secure link to Claude is here | <timestamp>`, from
  `no-reply-<token>@mail.anthropic.com`. It is DKIM-signed `d=mail.anthropic.com` with `h=`
  covering `to`.
- **Body.** One quoted-printable `text/html` part whose first URL is the `www.w3.org` XHTML
  namespace. It holds exactly one `https://claude.ai/magic-link#<32-character token>:<base64 of
the address>`, beside font, image and seven SendGrid click-tracking links
  (`url8792.mail.anthropic.com/ls/click`).
- **No code.** The only six-digit runs are CSS colours.
- **Which body is read.** A mail's body is its `text/plain` part when it has one, else its
  `text/html` part as written (`parse_inbound_email`). It is never a text rendering of the HTML,
  which drops every `href`, the magic link included.

**Sender link shapes.** A sender with a sampled shape has a **link shape** on its built-in profile
(`LoginSenderProfile::link_shape`; `claude`: the path `/magic-link`). Every channel keys it by the
DKIM-authenticated domain (`link_shape_for_sender_domain`), so the rule holds however the mail
arrived. From such a sender, extraction behaves as follows:

- **The link.** It takes the one distinct URL whose path is the shape's, carries no userinfo and
  has a host (`&amp;` undone). Two different links of the shape make the mail ambiguous, and
  neither is used (`no_link`).
- **No code beside it.** It takes no code beside that link.
- **The origin.** The origin is not part of the shape. The consumer that opens the link checks it
  against the site it signs in to (the Claude driver's `link-off-origin`).

From any other sender it takes the first URL. A code, from any sender and only where no shaped
link was found, comes from the mail's **visible text**: `<head>`, `<style>` and `<script>`
content and tags are removed, and a digit run glued to `#` is not a code. This replaces the
earlier rule, which took the first URL of every mail (`www.w3.org` for Claude's, then
`link-off-origin`) and a "code" from any six-to-eight-digit run, the mail's CSS colours included.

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
  the seam from the live Claude flow is the rest of CM5, specified in
  [Claude Email-Login Driver (CM5)](#claude-email-login-driver-cm5).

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
   driver. On the hosted platform the replica returns the held mail still sealed to the owner's
   public key, and a device or executor of the owner whose vault is unlocked opens it and extracts
   the link or code.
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
  that account on this server. On the hosted platform the client verifies the login-mail instance's
  attestation before `setup` and refuses to register a mailbox with an instance that fails it (§
  Threat Model and Security Invariants, hosted custody). The take handler builds the authenticator
  with an `AutonomyPolicy` that grants `PlusEmail` to that `mailbox_id` only. The client-side
  autonomy dial decides whether a driver uses the channel at all.

### REST API

The routes live under `/api/v1/login-mailboxes`. They are mounted only when `[inbound-email]`
configures inbound mailboxes (`mail-domain` or `address-template`). Otherwise every route returns
`404` with problem type `inbound-mailboxes-not-configured`. Errors follow the Problem+JSON
convention of [REST-Service/API.md](REST-Service/API.md). Every response carries
`Cache-Control: no-store`.

| Method and path                                               | Body                     | Success                                                                                                                                                                                                                              | Notes                                                                                                                                                                      |
| ------------------------------------------------------------- | ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `POST /login-mailboxes`                                       | `{account, slug?}`       | `201 {account, slug, address, registeredAt}`                                                                                                                                                                                         | Mints and registers. `address` appears only here and in `rotate`. `409 login-mailbox-exists` if the account already has one; `409 login-mailbox-limit` at the per-user cap |
| `GET /login-mailboxes`                                        | —                        | `200 [{account, slug, registeredAt, rotatedAt, pendingLogin}]`                                                                                                                                                                       | Metadata only, never an address or token. `pendingLogin` is `{nonce, profile, expiresAt}` or `null`                                                                        |
| `GET /login-mailboxes/{account}`                              | —                        | `200` (one item)                                                                                                                                                                                                                     |                                                                                                                                                                            |
| `POST /login-mailboxes/{account}/rotate`                      | —                        | `200 {account, slug, address, registeredAt}`                                                                                                                                                                                         | Closes any open pending login (held mail deleted)                                                                                                                          |
| `DELETE /login-mailboxes/{account}`                           | —                        | `204`                                                                                                                                                                                                                                | Unregisters the address, closes the pending login, deletes the owner row, all in one transaction                                                                           |
| `POST /login-mailboxes/{account}/pending-logins`              | `{profile, ttlSeconds?}` | `201 {nonce, profile, senderDomains, expiresAt}`                                                                                                                                                                                     | Supersedes (closes) any other open login of the mailbox                                                                                                                    |
| `POST /login-mailboxes/{account}/pending-logins/{nonce}/take` | —                        | `200 {nonce, senderDomain, link?, code?, consumedAt}`; on the hosted platform `200 {nonce, senderDomain, sealedMail, consumedAt}`, where `sealedMail` is the held mail sealed to the owner's public key and `link`/`code` are absent | `204` while nothing is held yet. `410 pending-login-gone` once the login is consumed, closed, superseded or expired                                                        |
| `DELETE /login-mailboxes/{account}/pending-logins/{nonce}`    | —                        | `204`                                                                                                                                                                                                                                | Close. `410` if it is no longer open                                                                                                                                       |
| `GET /login-mailboxes/{account}/arrivals?since=`              | —                        | `200 [{arrivedAt, senderDomain, authenticated, outcome}]`                                                                                                                                                                            | M23 part T2A: the mailbox's arrival record since an RFC 3339 time (default 24 hours ago), metadata only; rows older than 24 hours are pruned                               |
| `POST /login-mailboxes/{account}/activate`                    | the verification record  | `200` (the mailbox, `channelState: active`)                                                                                                                                                                                          | M23 part T2A: `pending-verification` -> `active` after the Tier-2 gate ([§ 5](#tier-2-scope-and-delivery-verification-gate)); `400`, `404`, `409` as there                 |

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
  subject hint until live samples confirm one. M23 part B adds `yahoo-forwarding-confirmation`
  (provisional `yahoo.com`, `yahoo-inc.com`; see
  [Yahoo Mail playbook](#yahoo-mail-playbook-part-b)), and M23 part C
  `proton-forwarding-confirmation` (provisional `proton.me`, `protonmail.com`, `protonmail.ch`;
  see [Proton Mail playbook](#proton-mail-playbook-part-c)). A deployment may add
  profiles in configuration: `[[inbound-email.login-sender-profiles]]` with `name`,
  `sender-domains` and an optional `subject-contains`. Built-in names cannot be redefined, and the
  list is empty by default. M7 uses a deployment-defined `acceptance` profile for its DKIM-signed
  test mail. Self-hosted operators use the same mechanism for providers the product does not ship.
  An unknown profile gets `400 unknown-sender-profile`.
- **Window.** `ttlSeconds` defaults to 300 and must be between 60 and 900 (`400` otherwise).
- **Channel state (M23 part T2A).** `POST /login-mailboxes` takes an optional `channelState`
  (`active`, the default, or `pending-verification` for a Tier-2 setup); the views carry
  `channelState` and, once activated, `activatedAt`. On a `pending-verification` mailbox a
  `purpose: login` open with a login sender profile is `409 channel-not-active`. An open takes an
  optional `purpose` (`login` or `probe`: the take of a probe wipes the link or code and returns
  neither) and, with the profile `custom-forwarding-confirmation` only, a
  `confirmationSenderDomain` (`400 confirmation-domain-refused` when it overlaps a login sender
  domain or the mail domain).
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
  server later. It prints the address once, followed by the recipe for the rule (§ 6: per
  `--provider`, for the `--sender-profile` domains); `--json` includes the address and the
  recipe as `filter`. `--mode playbook` (CM5) is specified in
  [§ 4 Tier-1 Playbook Contract](#4-tier-1-playbook-contract-cm5). `--mode agent-interactive`
  validates its options and resolves the setup agent's model (part T2B), stopping with
  `no-llm-endpoint` before anything is created when no LLM API proxy is configured; its contract is
  [§ 5](#5-tier-2-interactive-setup-agent-contract-cm5). `--mode auto` exits non-zero with "not
  implemented yet (CM5)". `--mode manual`'s `--provider` and `--copy`, the `verify` command and
  `--mode imap-read` are in [§ 6](#6-fallbacks-cm5).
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
  the login in the same transaction. The CLI prints it only with `--reveal`. On the hosted
  platform `take` returns the held mail still sealed to the owner's public key, and a device or
  executor of the owner whose vault is unlocked opens it.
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

They run on a SQLite file and on PostgreSQL where noted. Every run passes on both (reviewed
2026-10-20, Inbound Email M3B). The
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

## Claude Email-Login Driver (CM5)

> **Status:** ◐ Implemented and tested hermetically (Credential-Automation M23, CM5 "live Claude
> email-login driver", 2026-10-22); not yet run against claude.ai (the M23 LIVE item
> `M23-CLAUDE-EMAIL-LOGIN`). The labels of [Reading Claude's pages](#reading-claudes-pages) are
> provisional until that run.

Serves: CRED-AREQ4, CRED-AREQ8.

When the Claude browser session of an account's Agent Browser Profile has expired, the driver signs
that profile in again through Claude's passwordless email sign-in, with no human input unless
Claude shows a human check. It is the "live Claude flow" that calls the `LoginMailChannel` seam
([Production Login-Mailbox Entry Point](#production-login-mailbox-entry-point), "Out of scope"),
the consumer of the IMAP-read inbox ([§ 6](#6-fallbacks-cm5)), and the trigger of `--probe-trigger
driver` ([§ 5](#5-tier-2-interactive-setup-agent-contract-cm5), operator decision 3). It drives
the shape the [Per-Provider Login Email Survey](#per-provider-login-email-survey) records for
Anthropic: the mail carries a magic link and no code, and a link opened in a browser context
other than the requesting one yields a code to enter on the requesting page. A code-only mail is
still handled (the mock provider sends one).

### Inputs

- **The account**: a Claude account of the local registry. Other agents are refused.
- **Its Agent Browser Profile**: `--browser-profile`, else the account's recorded
  `browser_profile`. It must exist. A throw-away profile is never used, because the session must
  outlive the window (`no-browser-profile`).
- **The address Claude mails**: `--account-email`, else the profile's login expectation
  (`loginExpectations[].username`) for the sign-in origin (`no-account-email`). It is never logged,
  printed or reported.
- **The email channel**: `--channel apple-mail` (`AppleMailLoginLinkInbox`,
  [§ Apple Mail read (CLD-M8)](#apple-mail-read-cld-m8)), `--channel login-mailbox`
  (`RestLoginMailChannel` on the server the account's mailbox was set up on), `--channel
imap-read` (the verified `ImapLoginLinkInbox`, scoped to the account's address), or `auto` (the
  default). Under `auto`, Apple Mail comes first on a Mac with `~/Library/Mail`, unless `--server`
  names a login mailbox. Next comes the login mailbox when the account has one, then the IMAP-read
  factor when it has one, else the run fails with `no-email-channel`. An IMAP-read channel still
  pending verification is refused (`channel-refused`). An Apple Mail store the process may not
  read is refused with `full-disk-access-missing`.
- **The sign-in site**: `https://claude.ai` (sign-in page `/login`, signed-in page `/new`).
  It comes from the provider definition in the binary, and the CLI takes no other: `--sign-in-url`
  is removed (☐ planned). It is the only origin the window loads and the only one a mailed link may
  be on. A second real sign-in origin of a provider is added to that definition. Only a test names
  another site, through the library-level `ClaudeSignInSite::hermetic`, with a loopback mock, a
  synthetic mailbox and a synthetic account. No test contacts claude.ai. _Design choice, 2026-12-23._

### Window

The window rule of [§ 4](#4-tier-1-playbook-contract-cm5) ("Visible-window requirement") applies
unchanged. For a real site the driver runs in a headed, visible window (`ElectronSetupBrowser` over
the managed profile, on the operator's display), and it proves the window visible before the first
page. A hidden window exists only for a loopback mock (`FormBrowser`). The existing policy allows
no headless mode for a real provider, so the driver has none. Unattended means "no human input",
not "no window": an orchestrator without a display the operator can see gets `window-not-visible`
or no window, and falls through to its interactive path.

### Flow

1. **Already signed in.** Load the signed-in page. If the signed-in check (step 6) passes, stop with
   `already-signed-in`. Nothing is requested or opened. With `force_sign_in` (`--force-sign-in`),
   this step is skipped and step 3 loads the re-authentication page `/login?reauth=1` instead of
   `/login`. A re-login sets it when the consent mint reports `ReauthRequired`: the authorize page
   sent a profile that looks signed in to that page, so its signed-in home proves nothing.
2. **Open.** Open a pending login on the channel with the `claude` sender profile
   (`LoginMailChannel::open`, default window 300 seconds, 60 to 900), **before** the mail is
   requested, so that the mail the request triggers correlates.
3. **Request.** Load the sign-in page and clear a human check (below). When the page still waits
   for an earlier request's code ("Check your email"), press "Use a different email" to start
   over. Fill the email field, press "Continue with email", clear a human check (a check here
   re-runs the step), and require the page that waits for the mail: a "Check your email" heading
   or the code field. Anything else closes the login and fails `sign-in-page-unexpected`, naming
   the missing label and the page path. A site that redirects the sign-in page to a signed-in page
   fails in the same way.
4. **Await.** Take every 2 seconds until the login's `expires_at`. Nothing held yet (`204`) means
   wait. A gone login (`410`) means it was consumed, closed or superseded by a newer login of the
   same mailbox (another device's re-login): fail `pending-login-gone`, never retried, nothing
   closed, because the newer login owns the mailbox. A login the channel let expire with its
   window counts as a timeout. A missing mailbox (`404`) fails `no-login-mailbox`; a refusal
   (`400`, `409`) fails `channel-refused`. A transient failure (`503`, a rate limit, transport)
   is retried until the window ends, and fails `mailbox-unavailable` only if the last take failed
   too. When the window ends with no mail, the driver closes the login. If attempts remain
   (`--attempts`, default 2, at most 3), it goes back to step 2 for a new login and a resend.
   Otherwise it fails `no-login-mail`.
5. **Complete in the same browser.**
   - _A link_ (the mail carries one): refuse it unless it is on the site's origin (`https` for
     production; compared as the serialized origin, so a lookalike host, a host behind userinfo,
     an IDN homograph or another port is another origin) and carries no userinfo. Such a link is
     not loaded at all (`link-off-origin`, whose message names the site origin, never the link).
     Otherwise load it in the same browser, so that the provider sees the context that requested
     the sign-in. A link that redirects off the site's origin fails `link-off-origin` as well:
     nothing on the page it led to is read (no code is taken from it) and nothing is entered there.
     The same rule holds for every page of the flow: the driver types the address or a code, and
     reads a page, only on the site's origin, and a page that left it fails
     `sign-in-page-unexpected`. (In production the Electron host also refuses actions and loads off
     the window's origins; the driver's check does not depend on it.) A page headed "This link has expired" fails
     `link-rejected`. claude.ai answers every magic link, even in the requesting browser, with a code
     page: the heading "Use verification code to continue", the text "Enter this verification code
     where you first tried to sign in", the code, "Copy code", and a **"Sign in here instead"**
     control (sampled live 2026-12-10). When that control is shown (as a button or a link), the
     driver presses it; that signs this browser in (`link-then-sign-in-here`), and no code is typed.
     Without it, the code page is the cross-context case below. A page that is the provider's answer to another browser context ("Use this
     code to sign in", or "Use verification code to continue" without the control) is the
     cross-context case: take the mail's code, else the 6-digit code in
     one of that page's headings, load the sign-in page again (which, for the pending sign-in,
     shows the code entry), enter it, and press "Verify" (`link-then-code`). Without any code it
     fails `code-unavailable`.
   - _A code only_: enter it in the code field of the requesting page, which is still the active
     page, and press "Verify" (`code`).
   - A rejected code ("That code didn't work") fails `code-rejected`. It is not retried, because a
     code is single use and another attempt needs another mail.
6. **Confirm (the authenticated probe).** Load the signed-in page. It must stay on the site's
   origin, not be the sign-in page, be on a signed-in path (`/new`, `/chat/`, `/project/`,
   `/settings`, the paths the Electron Claude adapter's `verifyLogin` accepts), and show
   no email field. Otherwise the run fails `not-signed-in`. The orchestrator then runs its own
   check as well (below).
7. **Persist.** The session is the cookie the provider set in the browser's own profile, and the
   managed profile keeps it. The driver reads no cookie, markup or storage: `SetupBrowser` cannot,
   [§ 4](#4-tier-1-playbook-contract-cm5) "What the backend never reads". The CLI records in the
   profile's `metadata.json` `authenticatedOrigins[<origin>] = {lastAuthenticatedAt, method:
cookie-session}` and, if it is missing, the login expectation (origin and username), and it sets
   the account's `browser_profile`. Sealing that session into the vault as a `SessionBundle` is the
   existing collector's job over the profile ([Browser-Session-Migration.md](Browser-Session-Migration.md);
   `ah credentials push`), unchanged. The driver does not export cookies to build one.
8. **Close.** The take consumes the login. Every failure before the take closes the login it
   opened. The CLI closes the window on success and on failure.

Ctrl-C (CLI) or the run's `SetupCancel` cancels between steps (`cancelled`), and the open login is
closed. The operator closing the window ends the run (`window-closed`).

### Human checks and step-up

Claude, or the Cloudflare interstitial in front of it, may show a human check. Its headings are
"Verify you are human", "Just a moment" and "Checking your browser"
(`ClaudeSignInLocators::HUMAN_CHECK_MARKERS`). The driver **never** solves, clicks or types into a
CAPTCHA or challenge widget. In an attended run (`--step-up-timeout-seconds`, default 600, 30 to 3600) it uses the step-up pause of [§ 4](#4-tier-1-playbook-contract-cm5): it brings the window to
the front, proves it visible again, tells the operator that the check is theirs to complete, waits
until the page is no longer a check, and re-runs the interrupted step. A check that does not clear
in time fails `step-up-timed-out`. An unattended run (the orchestrator under `--non-interactive`,
or a library caller without a timeout) fails `step-up-required` at once, after closing any login
it opened. The report lists the checks the operator completed (`stepUps`).

### What is never logged

The account's address, the login address and its token, the link, the code, cookies and page
markup are never logged. Errors carry a failure code, the step and labels or paths, never a URL's
query or fragment, and no browser message from loading the link. The `--json` report carries
`account`, `outcome` (`signed-in` | `already-signed-in`), `shape` (`link` | `code` |
`link-then-code` | `link-then-sign-in-here`), `nonce`, `senderDomain`, `attempts`, `stepUps`, `signedInPath`, `channel` and
`browserProfile`. The link and the code are wiped from memory after use, and
`ResolvedLink` and `ClaudeLoginOptions` print redacted in `Debug`.

### Failure codes

`invalid-request`, `no-browser-profile`, `no-account-email`, `no-email-channel`,
`hidden-window-refused`, `window-not-visible`, `window-closed`, `cancelled`,
`sign-in-page-unexpected`, `step-up-required`, `step-up-timed-out`, `no-login-mail`,
`pending-login-gone`, `no-login-mailbox`, `channel-refused`, `mailbox-unavailable`,
`link-off-origin`, `link-rejected`, `code-unavailable`, `code-rejected`, `not-signed-in`,
`browser-failed`. The Apple Mail channel adds `full-disk-access-missing`, `no-apple-mail-store`,
`mail-host-unreachable` and `envelope-index-unreadable` ([§ Apple Mail read (CLD-M8)](#apple-mail-read-cld-m8)).

### Reading Claude's pages

As the Tier-1 playbooks do, the driver reads by roles, accessible names, labels and heading text
only, never by markup only a mock has (`ClaudeSignInLocators`). The email field is labelled
"Email". The buttons are "Continue with email", "Verify" and "Use a different email". The code
field is labelled "Verification code". The headings are "Check your email", "Use this code to sign
in", "That code didn't work" and "This link has expired". **These are provisional** until the live
run samples claude.ai. Every reader fails closed (`sign-in-page-unexpected`), so a label that
changed is reported with its name and the page path and is corrected in that table, never guessed
around.

### CLI

```text
ah credentials email-forwarding login <ACCOUNT> [--browser-profile <NAME>]
    [--account-email <EMAIL>] [--channel <auto|login-mailbox|imap-read|apple-mail>]
    [--window-seconds <N>] [--attempts <N>] [--step-up-timeout-seconds <N>]
    [--sign-in-url <URL>] [--vault-passphrase <P>] [--server <NAME|URL>]
    [--mail-host <local|HOST>]... [--force-sign-in] [--json]
```

Every refusal comes before a window opens or a login is opened: a non-Claude account, a missing
profile, address or channel, `--server` with `--channel imap-read` or `apple-mail`,
`--vault-passphrase` without `imap-read`, an Apple Mail store the process may not read
(`full-disk-access-missing`), a non-`https` or loopback `--sign-in-url`, and out-of-range numbers. On success it prints one
line, or the JSON report with `"action": "login"`. On failure it exits non-zero with the message
and code, and `--json` prints `{"action": "login-failed", "error": <code>, …}`. The command lives
in the `email-forwarding` group because it is that channel's consumer. `ah credentials reauth`
re-runs an agent's own credential acquisition, which is a different flow.

### Orchestrator

`LoginAcquisitionOrchestrator::with_email_login(Arc<dyn UnattendedEmailLogin>)` adds a step,
`email-login`, after the session import and **before** both the `--non-interactive` refusal and
the interactive login surface. The step needs nobody, unless Claude shows a human check. Its
attempt returns `Completed`, `NotApplicable(reason)` or `Failed {code, detail}`. Only `Completed`
followed by the runtime's own `verify_login` of the profile (the authenticated probe independent
of the driver: the Electron `verifyLogin` in production) ends acquisition. Anything else reports
the step and falls through, unchanged. The ah-cli implementation, `ProfileEmailLogin`, applies to
`ChatService::Claude` only. It uses the one Claude account whose `browser_profile` is the
profile's name (none or several: not applicable) and runs the CLI's plan with the defaults. Under
`--non-interactive` it never waits at a human check and opens the IMAP-read factor only with
`AH_VAULT_PASSPHRASE`, so nothing prompts. **Not yet wired** into `ah ask`'s re-acquisition path
(`cloud_coding.rs`): that path carries no resolved configuration to find the account's server.
Wiring it is an M23 follow-up deliverable.

### The Tier-2 probe trigger

`setup --mode agent-interactive --probe-trigger driver` (operator decision 3 of
[§ 5](#5-tier-2-interactive-setup-agent-contract-cm5), lifted 2026-10-22) is accepted for the
`claude` sender profile only and needs `--account-email`. Both refusals come before anything is
created. The gate's positive probe opens its probe login as before. Its "request a sign-in mail"
question (`OperatorQuestion::RequestProbeMail`) is then answered by `DriverProbeTrigger`, which
runs step 3 only (`request_sign_in_mail`) in a second visible window over a **throw-away**
profile. A mail request needs no session, and the web-mail window may hold the managed profile's
lock. The probe take still wipes the mail: the driver never takes, opens or enters it. If the
request fails, the operator is told the code and the probe fails as not requested. Every other
prompt still goes to the operator.

### Testing the driver

The tests are hermetic and run with no network. The fakes are justified in each test file's
header.

- **The mock site** is `ah-cred-test-server`'s `claude_login`: a loopback Claude-like sign-in with
  the labels above, a browser-context cookie, a mail of each shape (link and code, link only, code
  only), the cross-context answer, a resend, a human-check interstitial, a link that redirects off the
  site, a signed-in page, and counters. It renders no `data-*` attribute.
- **The mail** is relayed by the test, DKIM-signed with the fixture key (or unsigned, or signed for
  an unaligned domain): through the signed inbound message API of an in-process `ah-rest-server`
  (SQLite) to the login address, or into the embedded IMAP server.
- **The browsers** are `FormBrowser::with_cookies()`, the hermetic browser with a cookie jar
  (following redirects itself, loopback only), and in one test the production
  `ElectronSetupBrowser` (headed real Chromium over a managed profile, under
  `./scripts/xvfb-run-test.sh`).
- **The tests** are in `crates/ah-cli/tests/claude_email_login_m23.rs`:
  `test_claude_email_login_link_path_over_login_mailbox`, `test_claude_email_login_code_path`,
  `test_claude_email_login_imap_read_path`, `test_claude_email_login_times_out_and_closes`,
  `test_claude_email_login_refuses_spoofed_mail`,
  `test_claude_email_login_superseded_pending_login`,
  `test_claude_email_login_step_up_pauses_for_human_check`,
  `test_claude_email_login_sign_in_here_on_the_link_code_page` (the mock's
  `LinkContext::CodePageWithSignInHere`, claude.ai's live shape),
  `test_claude_email_login_never_logs_secrets`,
  `test_probe_trigger_driver_requests_sign_in_mail` and
  `test_real_chromium_claude_email_login_end_to_end`. The orchestrator step is covered by
  `orchestrator_tries_email_login_before_interactive_fallback` and
  `orchestrator_falls_through_when_email_login_does_not_sign_in`
  (`crates/ah-cli/src/login_acquisition/tests.rs`), and the CLI refusals by
  `plans_refuse_before_anything_opens` (`crates/ah-cli/src/credentials/email_login.rs`).

### Decisions

Recorded when the driver was implemented (2026-10-22). Operator review is pending.

1. **Link first, in the same context.** When the mail carries a link, the driver opens it in the
   requesting browser. This binds the session to that context, as the provider intends. The code
   is the fallback when the mail carries no link, and the path for the provider's cross-context
   answer.
2. **The session stays in the profile.** The driver persists nothing itself and reads no cookie.
   A `SessionBundle` is the existing collector's output from the managed profile, so this
   deviates, for that reason, from the request to "persist the session as a `SessionBundle`".
   Today the new session reaches the vault, and so other executors, at the next
   `ah credentials push`, which seals every managed profile
   (`reconcile_browser_profiles_into_vault`). Sealing
   it right after a sign-in, as [Browser-Session-Migration.md](Browser-Session-Migration.md)
   § "Collector A" describes for the refresh orchestrator, is an M23 follow-up (reviewed
   2026-10-22).
3. **One resend by default.** `--attempts 2`: a sign-in mail lost in transit is retried once, and
   at most three requests are made, to stay clear of the provider's rate limits.
4. **A visible window even unattended.** No headless mode for claude.ai, as § 4 requires for every
   real provider (bot detection, and the operator can see what runs in their profile).
5. **The probe trigger uses a throw-away profile** (see above).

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
- ☐ **M23 (CM4)**: The hosted login-mail receiver, the attested AgentHarborOS login-mail instance,
  which receives login mail itself and never through Amazon SES (Inbound Email M7), and
  `ForwardingSetupSession`.
- ✓ **Inbound Email M3B (M23 / CM5 broker wiring)**: the production login-mailbox entry point —
  owner-scoped `/api/v1/login-mailboxes` routes, `ah credentials email-forwarding
setup|status|rotate|revoke|receive`, the `LoginMailChannel` driver seam and revocation on account
  removal ([§ Production Login-Mailbox Entry Point](#production-login-mailbox-entry-point)).
- ◐ **M23 (CM5) part A (2026-10-20)**: `ForwardingSetupSession`, the Tier-1 playbook framework
  (step model, step-up pause and resume, visible-window enforcement, scope and delivery
  verification step) and the Consumer Gmail (settings UI + `gmail.settings.basic` API) and Google
  Workspace (delegated service-account API) playbooks, tested against hermetic mocks
  ([§ 4](#4-tier-1-playbook-contract-cm5)). The production browser backend followed in part A2.
- ✓ **M23 (CM5) part A2 (2026-10-20)**: the production visible-window browser backend `ElectronSetupBrowser`
  (a headed real Chromium launched by the Electron automation host over a debugging pipe, with
  visibility evidence), reading Gmail's real settings pages by role, name and text, the
  Gmail-like mock, the real-backend hermetic tests, `--browser-profile`, and one JSON document
  from `setup --mode playbook --json`
  ([§ Visible-window browser backend](#visible-window-browser-backend)), tested against hermetic
  mocks. Still open: the interactive live verification against a real Gmail account.
- ◐ **M23 (CM5) parts B and C**: the Outlook/M365, Yahoo Mail, Fastmail and Proton Mail playbooks
  (implemented, hermetic; the live verification is pending).
- ◐ **M23 (CM5) parts T2A, T2B and T2C**: the Tier-2 interactive setup agent (harness, tools and
  gate with a scripted policy; the LLM policy) and the fallbacks (manual forwarding with
  per-provider filter text and `verify`; opt-in IMAP read), specified in
  [§ 5](#5-tier-2-interactive-setup-agent-contract-cm5) and [§ 6](#6-fallbacks-cm5). Part T2A is
  implemented (2026-10-21): `forwarding_setup::agent`, `forwarding_setup::gate`,
  `forwarding_setup::outline`, the arrival record and activation
  (`20261021000001_login_mailbox_channel_state`, the `arrivals` and `activate` routes), the
  `outline` / `readText` / `refAct` / `findText` actions of the automation host, the custom
  web-mail mock, and `--mode agent-interactive`. Part T2B is implemented (2026-10-21):
  `crates/ah-cli/src/credentials/setup_agent_llm.rs` (`LlmSetupPolicy`), the shared
  chat-completions reader `ah_manager_agent::openai_chat`, and its two tests
  (`crates/ah-cli/tests/setup_agent_llm_m23.rs`, and the proxy scenario
  `tests/scenarios/credentials/setup_agent_custom_webmail.yaml` in
  `crates/ah-cli/tests/forwarding_setup_browser_m23.rs`). Part T2C is implemented (2026-10-21):
  `forwarding_setup::manual` and each provider module's `manual_recipe`, `verify`
  (`crates/ah-cli/src/credentials/email_forwarding_manual.rs`), the IMAP-read fallback
  (`crates/ah-cli/src/credentials/email_forwarding_imap.rs`, over `ah-bot-manager`'s
  `ImapEndpoint::examine`, `search_uids` and `fetch_peek`), tested in
  `crates/ah-cli/tests/credentials_email_forwarding.rs`; the checks against real providers are
  pending.
- ◐ **M23 (CM5) live Claude email-login driver (2026-10-22)**: `ah_credentials::claude_email_login`
  (`drive_claude_email_login`, `request_sign_in_mail`, `DriverProbeTrigger`), the CLI
  `email-forwarding login` and `ProfileEmailLogin` (`crates/ah-cli/src/credentials/email_login.rs`),
  the orchestrator step `with_email_login`, `--probe-trigger driver`, the mock
  `ah_cred_test_server::claude_login` and `FormBrowser::with_cookies`, tested hermetically
  ([§ Claude Email-Login Driver](#claude-email-login-driver-cm5)); the run against claude.ai and the
  wiring into `ah ask` are pending.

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
- [`crates/ah-credentials/src/forwarding_setup/`](../crates/ah-credentials/src/forwarding_setup/):
  the Tier-1 playbook framework (`PlaybookRunner`, step model, `StepUpDetector` and
  `OperatorPrompter`, `WindowMode` and `PlaybookTarget`, `ForwardingSetupSession`,
  `ConfirmationFollower`, `verify_scope`) and the Gmail settings-UI and Gmail API playbooks
  (`gmail.rs`, `gmail_api.rs`).
- [`crates/ah-cred-test-server/src/webmail/mod.rs`](../crates/ah-cred-test-server/src/webmail/mod.rs):
  the hermetic mock Gmail settings UI, Gmail API and service-account token endpoint;
  [`webmail/outlook.rs`](../crates/ah-cred-test-server/src/webmail/outlook.rs) and
  [`webmail/yahoo.rs`](../crates/ah-cred-test-server/src/webmail/yahoo.rs): the Outlook-on-the-web,
  Microsoft Graph and device-code mock, and the Yahoo-like mock (part B).
- [`crates/ah-credentials/src/claude_email_login.rs`](../crates/ah-credentials/src/claude_email_login.rs):
  the live Claude email-login driver (`ClaudeSignInSite`, `ClaudeSignInLocators`,
  `drive_claude_email_login`, `request_sign_in_mail`, `DriverProbeTrigger`);
  [`crates/ah-cli/src/credentials/email_login.rs`](../crates/ah-cli/src/credentials/email_login.rs):
  `email-forwarding login`, the channel choice, `record_signed_in`, `ProfileEmailLogin` (the
  orchestrator's `UnattendedEmailLogin`) and `ElectronSignInMailRequester`;
  [`crates/ah-cred-test-server/src/claude_login.rs`](../crates/ah-cred-test-server/src/claude_login.rs):
  the hermetic Claude-like sign-in site.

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
- [`crates/ah-rest-server/tests/email_forwarding_playbooks.rs`](../crates/ah-rest-server/tests/email_forwarding_playbooks.rs)
  (Tier-1 playbooks through the real inbound message API and login mailboxes):
  `test_gmail_forwarding_rule_forwards_only_provider_mail` and
  `test_browser_automated_email_forwarding_confirms_and_creates_scoped_filter`.
- [`crates/ah-credentials/tests/forwarding_playbooks_m23.rs`](../crates/ah-credentials/tests/forwarding_playbooks_m23.rs)
  (the framework against the mock web-mail and the in-memory correlation engine):
  `test_forwarding_playbook_step_up_pause_resumes`,
  `test_forwarding_playbook_step_up_timeout_reports_residue`,
  `test_forwarding_playbook_cancel_reports_residue`,
  `test_forwarding_playbook_hidden_window_refused_for_real_provider`,
  `test_forwarding_scope_gate_rejects_unscoped_rule_and_global_forwarding`,
  `test_workspace_api_playbook_creates_address_and_scoped_filter`,
  `test_forwarding_setup_session_refuses_login_profiles_and_foreign_links`, and
  `test_confirmation_follower_stays_on_provider_origins`.
- Part A2 (M23): `test_gmail_settings_reader_reads_realistic_markup_and_fails_closed`
  and `test_webmail_mock_renders_no_mock_only_attributes` (`forwarding_playbooks_m23.rs`);
  `test_production_setup_browser_refuses_hidden_mode` and
  `test_setup_playbook_json_is_one_document` (`ah-cli`);
  `test_setup_browser_open_is_headed_and_exposes_no_storage` (`automation-rpc.test.ts`); and
  `test_real_browser_backend_drives_mock_gmail_end_to_end`
  (`crates/ah-cli/tests/forwarding_setup_browser_m23.rs`).
- Part B (M23): `test_outlook_graph_playbook_creates_sender_scoped_rule`,
  `test_outlook_tenant_blocks_external_forwarding_reports_policy`,
  `test_outlook_browser_playbook_against_mock_owa`,
  `test_yahoo_playbook_forwards_sender_only_or_refuses`,
  `test_yahoo_without_per_sender_forward_offers_fallbacks` and
  `test_outlook_scope_gate_rule_only_model` (`forwarding_playbooks_m23.rs`);
  `test_setup_browser_refuses_offscreen_window` (`ah-cli`) with its host counterpart in
  `automation-rpc.test.ts`; and `test_real_browser_backend_drives_mock_owa_end_to_end`,
  `test_real_browser_backend_drives_mock_yahoo_end_to_end` and
  `test_real_browser_backend_repairs_offscreen_and_refuses_headless`
  (`forwarding_setup_browser_m23.rs`).
- The live Claude email-login driver (M23 / CM5, 2026-10-22):
  [`crates/ah-cli/tests/claude_email_login_m23.rs`](../crates/ah-cli/tests/claude_email_login_m23.rs)
  (the ten tests of [Testing the driver](#testing-the-driver), the last one in a headed real
  Chromium), and the orchestrator and planning tests named there.
