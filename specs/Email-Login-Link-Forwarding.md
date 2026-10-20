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
| `ForwardingSetupSession` inbound auto-confirmation for mail-provider verification emails                                          | ✓      | [`crates/ah-credentials/src/forwarding_setup/session.rs`](../crates/ah-credentials/src/forwarding_setup/session.rs) (M23 / CM5 part A; the Gmail confirmation profile)                                                                                    |
| Tier-1 playbook framework: step model, step-up pause and resume, visible-window enforcement, scope gate                           | ✓      | [`crates/ah-credentials/src/forwarding_setup/`](../crates/ah-credentials/src/forwarding_setup/) ([§ 4](#4-tier-1-playbook-contract-cm5); M23 / CM5 part A)                                                                                                |
| Tier-1 playbooks: Consumer Gmail, Google Workspace                                                                                | ◐      | UI and API paths tested against hermetic mocks; the CLI runs the API paths; the production visible-window browser backend is planned (M23 / CM5)                                                                                                          |
| Tier-1 playbooks: Outlook/M365, Yahoo Mail, Fastmail, Proton Mail                                                                 | ☐      | Specified in [§ 4](#provider-playbooks); planned (M23 / CM5 parts B and C)                                                                                                                                                                                |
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

| Email Provider       | Primary Automation Mechanism                                                                                                                                                                                                                                                                                                                                                                             | Step-Up / Re-Auth Handling                                                                                         |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ |
| **Gmail (Consumer)** | `ah browser` drives Gmail Forwarding and POP/IMAP settings (`mail.google.com`) to register `<inbound>`, auto-confirms via `ForwardingSetupSession`, keeps global forwarding **disabled**, and creates the `from:mail.anthropic.com` filter via `#settings/filters` or `gmail.settings.basic`                                                                                                             | Surfaces `LocalDesktop` / `RemoteView` window if Google prompts for a brief "Verify it's you" passkey/password tap |
| **Google Workspace** | Domain-wide delegated service account (`forwardingAddresses.create` + `filters.create`) when admin credentials are provided; otherwise uses the Consumer Gmail `ah browser` playbook                                                                                                                                                                                                                     | Zero-touch with service account; same step-up surface as consumer Gmail otherwise                                  |
| **Outlook / M365**   | Microsoft Graph `mailFolders('inbox')/messageRules` API when OAuth is granted, or `ah browser` playbook driving `outlook.office.com/mail/options/mail/rules` (`From` contains `mail.anthropic.com` → `Forward to <inbound>`)                                                                                                                                                                             | Surfaces browser window only if Microsoft requests step-up MFA                                                     |
| **Fastmail**         | Fastmail `FilterRule` / `SieveScript` API when an API token is provided, or `ah browser` playbook driving `app.fastmail.com/settings/rules` + `ForwardingSetupSession` auto-confirm                                                                                                                                                                                                                      | Prompts or surfaces window if Fastmail requests sudo password                                                      |
| **Proton Mail**      | `ah browser` playbook driving `mail.proton.me` Settings → Filters → Add Sieve/Custom filter (`if address :domain :is "from" "mail.anthropic.com" { redirect "<inbound>"; keep; }`) + `ForwardingSetupSession` auto-confirm                                                                                                                                                                               | Surfaces window if Proton prompts for password/2FA confirmation when adding the external forwarding address        |
| **Yahoo Mail**       | `ah browser` playbook: registers and verifies `<inbound>` under Settings → More Settings → Mailboxes → Forwarding (`ForwardingSetupSession` auto-confirm) only when the account's filter editor offers a per-sender forward action; mailbox-wide forwarding (Yahoo Mail Plus only) is never enabled. Without a per-sender forward action it stops and offers the fallbacks of [§ 4](#provider-playbooks) | Surfaces window on Yahoo's re-auth (account key or password) prompt                                                |
| **Zoho / iCloud**    | Curated `ah browser` playbooks driving the provider's Settings → Forwarding & Filter rules with `ForwardingSetupSession` auto-confirm (beyond the M23 Tier-1 set)                                                                                                                                                                                                                                        | Surfaces window on provider re-auth prompt                                                                         |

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

The exact checks, and how a playbook reports a failed gate, are defined in
[§ 4 "Scope and delivery verification step"](#scope-and-delivery-verification-step).

### 4. Tier-1 Playbook Contract (CM5)

> **Status:** ◐ Partially implemented (Credential-Automation M23, part A, 2026-10-20). The
> framework (step model, step-up pause and resume, visible-window enforcement,
> `ForwardingSetupSession`, the verification step) and the Consumer Gmail and Google Workspace
> playbooks (Gmail settings UI and Gmail API paths) are implemented and tested against hermetic
> mocks. The production visible-window browser backend that drives the Gmail settings UI in the
> operator's browser is not implemented yet, so the CLI runs the API paths only (see
> [Playbook CLI](#playbook-cli)). The Outlook / Microsoft 365, Yahoo Mail, Fastmail and Proton
> Mail playbooks are specified here and implemented in parts B and C. No playbook has been run
> against a real account yet: the Gmail playbook's locators follow the labels of Gmail's settings
> pages, and the interactive live verification of M23 confirms them. The settings-UI playbook
> reads the forwarding state from attributes only the hermetic mock renders, so it runs only
> against the mock until the visible-window backend reads Gmail's real settings pages. Consumer
> Gmail setup through the settings UI therefore does not work end to end in production yet.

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
  --browser-profile <NAME>           The Agent Browser Profile in which the web-mail is signed in
  --gmail-access-token-file <FILE>   Consumer Gmail API path: an OAuth access token granted
                                     gmail.settings.basic (read from the file, never echoed)
  --service-account-key <FILE>       Google Workspace API path: a service-account key with
                                     domain-wide delegation
  --workspace-user <EMAIL>           Google Workspace API path: the mailbox the service account
                                     acts as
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
  a step-up timeout out of range. Until the visible-window browser backend exists, `--via browser`
  (the default) is refused the same way ("needs the visible-window browser backend"), so part A
  runs only `--via api`.
- `--mode auto` (pick a Tier-1 playbook, otherwise Tier 2) and `--mode agent-interactive` stay
  planned.

#### Step model

A playbook is an ordered list of **typed steps**. The runner (`PlaybookRunner`) executes them in
order and records each outcome in a transcript.

| Step kind           | What it does                                                                                                                                                                                                                                         |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Browser`           | Drives the provider's settings UI in the visible window: navigate, fill, select and click by `Locator`.                                                                                                                                              |
| `Api`               | Calls the provider's settings API (Gmail API, Microsoft Graph, Fastmail JMAP).                                                                                                                                                                       |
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
   checkpoint.
2. **Prompt.** On detection, the runner records a `StepUp` step and calls the
   `OperatorPrompter` with a `StepUpPrompt`: the provider, the challenge kind (`password`,
   `passkey`, `device-prompt`, `emailed-code`, `unknown`), and plain instructions ("Google is
   asking you to confirm it's you in the browser window. Complete the prompt there; setup
   continues by itself."). The prompt never contains a secret, and Agent Harbor never reads or
   types the factor.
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

#### ForwardingSetupSession contract

`ForwardingSetupSession` is the setup-time consumer of the login mailbox
([Production Login-Mailbox Entry Point](#production-login-mailbox-entry-point)):

- It opens a pending login on the account's mailbox through `LoginMailChannel`, with the
  provider's **forwarding-confirmation sender profile** (`google-forwarding-confirmation` for
  Gmail and Workspace; the other providers' profiles are added with their playbooks). It refuses
  every other profile, so it can never take a login magic-link.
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

**Decision: forward-all to another address.** Global forwarding to an address that is **not** the
inbound address is the operator's own configuration. It forwards nothing to Agent Harbor, so the
playbook does not change it and the gate passes. The report notes it. Global forwarding to the
inbound address is the least-privilege violation the gate exists for: the playbook turns it off,
and the gate fails if it is still on.

A failed gate is reported with the violations. The playbook does not delete what it created,
because a human must decide whether an existing filter is theirs. The failed gate means the
account's email channel is not marked `Verified`.

#### Provider playbooks

| Provider                    | Confirmation profile             | Playbook (part)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| --------------------------- | -------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Consumer Gmail**          | `google-forwarding-confirmation` | (A, implemented.) **UI:** `#settings/fwdandpop`: "Add a forwarding address", enter the inbound address, "Next", "Proceed"; `AwaitConfirmation`; reload until the address shows as confirmed; leave "Disable forwarding" selected; `#settings/filters`: "Create a new filter", From = the profile domains, "Create filter", "Forward it to" the inbound address, "Create filter"; `Verify`. **API** (`--via api`): the operator adds the address in Gmail's settings, because consumer clients cannot call `forwardingAddresses.create`; the playbook waits for it to appear (`forwardingAddresses.get`), confirms it, creates the filter with `users.settings.filters.create` (`gmail.settings.basic`), and verifies with `forwardingAddresses.list`, `autoForwarding.get` and `filters.list`.                                                                                                                                                                                                                             |
| **Google Workspace**        | `google-forwarding-confirmation` | (A, implemented.) **API with domain-wide delegation:** a service-account JWT (RFC 7523) for `--workspace-user` with `gmail.settings.basic` and `gmail.settings.sharing`; `forwardingAddresses.create` (pending when Google requires confirmation; otherwise already accepted); `AwaitConfirmation` when pending; `filters.create`; `autoForwarding.update` to disable it only when it targets the inbound address; `Verify`. **Without delegation:** the Consumer Gmail UI playbook, unchanged.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| **Outlook / Microsoft 365** | Added in part B                  | **API:** Microsoft Graph `POST /me/mailFolders('inbox')/messageRules` with `conditions.senderContains` = the profile domains and `actions.forwardTo` = the inbound address (`MailboxSettings.ReadWrite`); Graph needs no destination confirmation. **UI:** `outlook.office.com/mail/options/mail/rules`: "Add new rule", condition "From" contains the domains, action "Forward to". Tenants that block external auto-forwarding (Exchange Online outbound spam policy) make the rule inert; the delivery probe detects this, and the report names the policy.                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| **Yahoo Mail**              | Added in part B                  | Yahoo's documented forwarding (Settings → More Settings → Mailboxes → primary mailbox → Forwarding, then "Verify", which mails a link to the forwarding address) forwards **all** mail. It requires Yahoo Mail Plus (or Access + Forwarding) and is not offered in every locale. Yahoo's filters (Settings → More Settings → Filters) document a "move to folder" action; some third-party guides describe a per-sender "Forward to" action, which we have not confirmed. The playbook therefore probes the filter editor: **if** it offers a forward action, the playbook registers and confirms the address (`ForwardingSetupSession`), creates a `From` contains filter with that action, leaves mailbox-wide forwarding off, and runs `Verify`. **If not**, sender-scoped forwarding is impossible on that account. The playbook never turns on mailbox-wide forwarding, because that would send the whole inbox to Agent Harbor. It stops with `sender-scoped-forwarding-unavailable` and offers the fallbacks below. |
| **Fastmail**                | Added in part C                  | **API:** JMAP `SieveScript/set` (RFC 9661) with an API token, adding `if address :domain :is "from" [<domains>] { redirect :copy "<inbound>"; }`; Fastmail confirms forwarding targets of rules by mail, which `ForwardingSetupSession` consumes. **UI:** `app.fastmail.com/settings/rules` with the sudo-password step-up.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| **Proton Mail**             | Added in part C                  | **UI only** (no public settings API): Settings → Filters → Add Sieve filter with `if address :domain :is "from" [<domains>] { redirect "<inbound>"; keep; }`. On plans without external forwarding, Settings → "Forward emails" with a sender condition. Proton confirms an external forwarding address by mail (`ForwardingSetupSession`) and challenges with password and 2FA (`StepUp`). Proton's end-to-end encryption means forwarded mail reaches Agent Harbor as Proton re-sends it; the delivery probe confirms that DKIM still verifies.                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |

**Fallbacks when sender-scoped forwarding is impossible** (Yahoo without a forward action on its
filters, a Microsoft 365 tenant that blocks external forwarding, or any other provider that
cannot scope by sender):

1. **Manual relay** (least privilege, not unattended): at login time the operator runs
   `ah credentials email-forwarding receive <ACCOUNT> --profile claude --reveal` after forwarding
   the single login mail by hand, or reads the code and enters it at the `LoginRequest` prompt.
2. **Change the login address** of the LLM account to an address on a provider that can scope
   forwarding, for example a Gmail or Fastmail address, or a domain address with Cloudflare Email
   Routing rules.
3. **Opt-in IMAP read** (`ImapEmailSource`, with a Yahoo app password): explicit and
   non-default. It warns that it grants whole-mailbox read access.

Mailbox-wide forwarding to the inbound address is never offered as a fallback.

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
  sender domains); `--json` includes the address. `--mode playbook` (CM5) is specified in
  [§ 4 Tier-1 Playbook Contract](#4-tier-1-playbook-contract-cm5). `--mode auto` and
  `--mode agent-interactive` exit non-zero with "not implemented yet (CM5)".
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
- ◐ **M23 (CM5) part A (2026-10-20)**: `ForwardingSetupSession`, the Tier-1 playbook framework
  (step model, step-up pause and resume, visible-window enforcement, scope and delivery
  verification step) and the Consumer Gmail (settings UI + `gmail.settings.basic` API) and Google
  Workspace (delegated service-account API) playbooks, tested against hermetic mocks
  ([§ 4](#4-tier-1-playbook-contract-cm5)). Still planned: the production visible-window browser
  backend for the UI paths.
- ☐ **M23 (CM5) parts B and C**: the Outlook/M365, Yahoo Mail, Fastmail and Proton Mail playbooks,
  and the Tier-2 interactive agent-driven `ah browser` / `ah desktop` setup workflow.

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
- [`crates/ah-cred-test-server/src/webmail.rs`](../crates/ah-cred-test-server/src/webmail.rs): the
  hermetic mock Gmail settings UI, Gmail API and service-account token endpoint.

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
