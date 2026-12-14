---
title: Hard-Credential Enrollment & Credential Transfer
status: Draft
last_updated: 2026-12-10
related:
  - Credential-Automation.md
  - Credential-Minting-and-Sync.md
  - Browser-Session-Migration.md
  - Interactive-Login-Requests.md
  - Email-Login-Link-Forwarding.md
  - Credentials-Management.md
  - CLI/credentials.md
---

# Hard-Credential Enrollment & Credential Transfer

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ4, CRED-AREQ6, CRED-AREQ9
([Credential-Automation.md § Authoritative Requirements](Credential-Automation.md#authoritative-requirements)).

## Overview

This specification defines two user-facing workflows in the credential-automation subsystem:

1. **Soft-credential capture and optional hard-credential enrollment at Add-account / Import time** —
   every completed sign-in or personal-browser profile import captures a **soft credential** (a
   long-lived issued token, a portable `SessionBundle`, or an OAuth token pair) so sessions can
   start warm immediately. Both single-account "Add account" and **multi-profile personal browser
   batch onboarding** (`ah credentials import --from-browser`) let the developer choose whether
   Agent Harbor should _also_ enroll **hard credentials** (an AH-managed soft-passkey, TOTP seed, or
   least-privilege email magic-link channel configured via shipped deterministic playbooks or
   interactive `ah browser` / `ah desktop` agent automation) for unattended renewal, or operate in a
   **soft-credential-only (`LoginAutonomy::HumanAlways`)** posture with manual refresh on expiry.
2. **Credential transfer, local → remote server / platform** — CLI and WebUI flows to move captured
   soft credentials (issued tokens, portable `SessionBundle`s, and opt-in `RotatingToken` handoffs)
   and enrolled hard-credential factors from a local Agent Harbor workstation to a remote Agent
   Harbor server or the hosted platform ("log in where the browser is, run where the compute is").

## Implementation Status

| Component                                                                      | Status | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| ------------------------------------------------------------------------------ | ------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /api/v1/login-capabilities/{provider}` and per-provider table             | ✓      | [`enrollment.rs`](../crates/ah-credentials/src/enrollment.rs), [`handlers/login.rs`](../crates/ah-rest-server/src/handlers/login.rs) (M16)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `CreateLoginRequest` contract (`purpose`, `autonomy`, `enroll`)                | ✓      | [`ah-rest-api-contract`](../crates/ah-rest-api-contract), persisted per login request (M16)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| WebUI Add-account consent step and progressive method picker                   | ✓      | Benefit headline, keep-signed-in toggle, Advanced method picker, transparency expander, Google DBSC notice (M16)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| Vault-bridge `ah credentials push` / `pull` / `sync`                           | ✓      | [`vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs), [`sync.rs`](../crates/ah-cli/src/credentials/sync.rs); M21 adds the tier policy ([`sync_policy.rs`](../crates/ah-cli/src/credentials/sync_policy.rs)): DBSC refusal, enrolled hard-factor objects, per-credential outcomes. `--dry-run` still previews object versions only, not the per-credential plan of 2.4                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Post-login hard-credential enrollment drivers (`Passkey`, `Totp`, email)       | ◐      | M17: `ah credentials enroll` runs the passkey, TOTP and email drivers, verified hermetically ([§ 1.5.1](#151-m17-implementation-notes)); `setup-token` mint runs the M20 CDP consent mint hermetically (§ 1.5.1); the WebUI enrollment step is § 1.5.2                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Multi-profile personal browser discovery, 1:1 vault sealing & batch token mint | ◐      | M20: `ah credentials scan --browsers` ([`scan.rs`](../crates/browser-credentials-migration/src/scan.rs)) and `ah credentials import --from-browser` with `--all-profiles`, `--refresh` and `--mint-tokens` ([`import_browser.rs`](../crates/ah-cli/src/credentials/import_browser.rs)): one account and managed Agent Browser Profile per pair, sealed as that profile's `acct/<profile>/browser-profile` object (cookies only) right away when the vault unlocks, else at the next `ah credentials push`, and `claude` tokens minted by the CDP consent driver in each managed profile (hermetic; `--consent-url` or `AH_MINT_CONSENT_URL` required). Remaining: `localStorage` / `IndexedDB` capture (sealed by M21), Linux `v11` cookies, all Windows Chromium cookies (DPAPI), Safari, the `codex login` mint, `--setup-email-forwarding`, live verification |
| Automated email magic-link forwarding setup (Tier-1 playbooks + Tier-2 agent)  | ◐      | M23: `ah credentials email-forwarding setup` with `ForwardingSetupSession` auto-confirmation, `--mode playbook` (Consumer Gmail, Google Workspace, Outlook/M365, Fastmail, Proton Mail; Yahoo Mail refuses real accounts until its forward path is confirmed), `--mode agent-interactive` (Tier 2, web-mail only) and the `manual` / `imap-read` fallbacks, tested against hermetic mocks only ([Email-Login-Link-Forwarding.md § Implementation Status](Email-Login-Link-Forwarding.md#implementation-status)). Remaining: live runs against real accounts, the hosted inbound adapter (Inbound Email M6, M7), `--mode auto`, an `ah desktop` surface (undecided; refused today), the open CM5 follow-ups                                                                                                                                                       |
| Standalone `.ahc` bundle `export` / `import` and WebUI "Push to platform"      | ☐      | Planned (H4)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |

---

## Part 1 — Soft-Credential Capture & Hard-Credential Enrollment

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ4, CRED-AREQ9.

### 1.1 Principle: Warm Soft Credentials First, Optional Hard Credentials for Unattended Renewal

Every sign-in produces a **soft credential** that serves agent runs and browser-chat sessions
immediately until it expires. Enrolling a **hard credential** is a separate, optional grant that
lets Agent Harbor re-authenticate unattended when the soft credential expires:

| Artifact Agent Harbor can hold                           | Tier | `CredentialKind` / Store                                                                        | Role in lifecycle                                                                                  |
| -------------------------------------------------------- | ---- | ----------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
| Long-lived issued token (API key, Claude `setup-token`)  | Soft | `LongLivedIssuedToken` (shared)                                                                 | **Serving credential** — warms CLI/API sessions fleet-wide for months (~1yr for `setup-token`)     |
| Portable browser session (`SessionBundle`, `Migratable`) | Soft | `BrowserSession` (managed Agent Browser Profile, vault object `acct/<profile>/browser-profile`) | **Serving credential** — warms browser/chat sessions immediately across executors without re-login |
| Rotating OAuth token (`auth.json`, OAuth refresh token)  | Soft | `RotatingToken` (executor-scoped/handoff)                                                       | **Serving credential** — serves one active executor lineage; transferable on opt-in handoff        |
| TOTP seed                                                | Hard | `SecretTier::TwoFactor`                                                                         | **Unattended renewal** — generates 2FA codes during background re-login                            |
| AH-managed soft-passkey (non-attested)                   | Hard | `SoftTokenCredential` (vault-sealed)                                                            | **Unattended renewal** — completes WebAuthn login at the provider origin via CDP                   |
| Email inbox channel (scoped forwarding / mailbox read)   | Hard | `InboundAddress` (`email_link.rs`)                                                              | **Unattended renewal** — consumes magic-links / email OTPs during background re-login              |
| Hardware/platform passkey, push-approval, DBSC session   | —    | not holdable / not migratable                                                                   | **Human-always** — escalates to the developer via `LoginRequest`                                   |

**Two first-class developer postures:**

1. **Soft + Hard (`LoginAutonomy::StoredFactors`):** Agent Harbor captures and syncs the soft
   credential so sessions start warm immediately, _and_ enrolls a hard factor so it can renew the
   soft credential unattended when it expires.
2. **Soft-only (`LoginAutonomy::HumanAlways`, `enroll: []`):** For developers who prefer never to
   hand account-takeover factors to Agent Harbor ([Credential-Threat-Model.md](Credential-Threat-Model.md)),
   Agent Harbor captures and syncs only the soft credential (`LongLivedIssuedToken`, portable
   `SessionBundle`, or opt-in `RotatingToken`). Sessions still start immediately with zero login
   latency; when the soft credential approaches expiry, Agent Harbor surfaces a `RefreshUrgency`
   notice so the developer can manually refresh and re-sync.

**Developers see outcomes, not mechanism jargon.** The consent UI presents what their agents gain
and what access they grant; the underlying factor is selected from the per-provider capability map
and disclosed in the transparency and Advanced expanders.

### 1.2 Per-Provider Capability Descriptor

Serves: CRED-AREQ3, CRED-AREQ4.

The WebUI renders the consent step from a per-provider descriptor served by
`GET /api/v1/login-capabilities/{provider}` so copy and available options are data-driven:

```jsonc
{
  "provider": "chatgpt",
  // Benefit bullets shown under the headline (editable catalog, provider-specific).
  "benefits": ["Deep Research", "Pro models", "Projects", "your plan's limits"],
  // The optional "keep signed in automatically" hard-credential grant.
  "keepSignedIn": {
    "available": true,
    "methods": ["passkey", "totp"], // ordered by preference; [] when unavailable
    "default": "passkey",
  },
  // The "mint a long-lived token" soft-credential grant.
  "issuedToken": { "available": false },
  // Shown when unattended renewal is not possible (e.g. Google/DBSC): a plain-language notice.
  "notice": null,
  // Default autonomy level when "keep signed in" is checked.
  "defaultAutonomy": "stored_factors",
}
```

Provider capability matrix (from [Credential-Automation-Discovery.md](Credential-Automation-Discovery.md) D2):

| Provider  | Benefits (example)                       | Portable `SessionBundle` | `issuedToken` (soft)                 | `keepSignedIn.methods` (hard) | Notice                                                                                                                                                           |
| --------- | ---------------------------------------- | ------------------------ | ------------------------------------ | ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `chatgpt` | Deep Research, Pro models, Projects      | ✓ `Migratable`           | —                                    | `[passkey, totp]`             | —                                                                                                                                                                |
| `claude`  | Claude Max limits, Projects, Claude Code | ✓ `Migratable`           | `setup-token` (~1yr) **recommended** | `[email, passkey]`            | —                                                                                                                                                                |
| `cursor`  | Cursor Pro model pool                    | ✓ `Migratable`           | `api-key`                            | `[passkey, totp]`             | —                                                                                                                                                                |
| `grok`    | SuperGrok models, DeepSearch             | ✓ `Migratable`           | —                                    | `[passkey, totp]`             | —                                                                                                                                                                |
| `gemini`  | Gemini Advanced, Deep Research           | ✗ `DeviceBound` (DBSC)   | —                                    | `[]`                          | "Google requires you to approve sign-ins yourself. Agent Harbor will notify you when it needs a quick sign-in; it can't keep this account signed in unattended." |

_(Note: in the shipped capability table [M16], `passkey` is withheld from `keepSignedIn.methods`
until per-provider non-attested soft-passkey acceptance is confirmed in the M15 live suite;
`claude` offers `[email]` and `chatgpt`/`cursor`/`grok` offer `[totp]`.)_

The matrix says what a provider supports. A deployment offers hard factors only when it
also passes the threat model's gate before hard credentials
([Credential-Threat-Model.md §3](Credential-Threat-Model.md#3-controls-the-product-provides-or-must-provide), control 9): the server
checks its own configuration for each control that gate names, and while any is missing it
serves `keepSignedIn` as `{ "available": false, "methods": [] }` with a `notice` naming the
missing control, and refuses enrollment of a hard factor (§1.5) and transfer of one
(Part 2) with the same reason.

### 1.3 The Consent UX

Serves: CRED-AREQ3, CRED-AREQ4.

```
Connect your ChatGPT account
Your agents will be able to use Deep Research, Pro models, Projects, and your plan's limits.

[x] Keep this account signed in automatically   (recommended)
    Agent Harbor renews access on its own when your session expires — your agents
    won't stall waiting for you to log back in.
    Sets up a sign-in method Agent Harbor can use. You'll approve one quick extra
    step during sign-in.                                   [ What's stored & how to revoke ▾ ]

[ ] Allow unattended & scheduled runs
    Let agents use this account during overnight/scheduled runs when you're not
    around to approve prompts.

[ ] Create a long-lived access token            (Claude only; recommended for Claude)
    Mint a ~1-year token so headless agents run without storing your login at all.

                                                [ Continue to sign in → ]
```

- **Soft-only vs. Soft + Hard selection:**
  - Leaving **Keep this account signed in automatically** unchecked (or checking only **Create a
    long-lived access token** on Claude) sets `autonomy = HumanAlways` and `enroll = []`. Agent
    Harbor still captures the **soft credential** (`LongLivedIssuedToken` and/or portable
    `SessionBundle`) and syncs it so sessions start immediately; when the soft credential expires,
    Agent Harbor notifies the developer to refresh manually.
  - Checking **Keep this account signed in automatically** sets `autonomy = StoredFactors` and
    auto-selects the highest-preference available method (`passkey > totp > email`).
- **Progressive method disclosure:** An **Advanced ▾** expander lets the developer override the
  hard-credential method:
  - _Register an Agent Harbor passkey_ — "One approval now; unattended forever. Revoke by removing
    'Agent Harbor' from your account's passkeys."
  - _Save your authenticator (2FA) code_ — "You'll scan a new code or paste your setup key."
  - _Receive sign-in links by email_ — "A private, revocable forwarding address, sign-in emails
    only."
- **Honest unavailability:** When `keepSignedIn.available == false` (Google/Gemini), the checkbox
  is replaced by `notice`. The account still connects and captures its local credential; renewal
  escalates via `LoginRequest`.
- **Transparency expander:** Discloses what Agent Harbor stores, what it will do (re-sign-in only;
  never changes account settings), how to revoke, and the active autonomy badge (_Notify me_ /
  _Stored factors_ / _+ SMS_).

### 1.4 Contract Additions

Serves: CRED-AREQ3, CRED-AREQ4.

`CreateLoginRequest` (`ah-rest-api-contract` + `ah-rest-client`) carries three optional fields that
default to the soft-credential-only (`SessionOnly` / `HumanAlways`) posture:

```rust
pub enum LoginPurpose { SessionOnly, PersistentAccount, MintIssuedToken } // default SessionOnly
pub enum LoginAutonomy { HumanAlways, StoredFactors, PlusSms }           // default HumanAlways
pub enum EnrollFactor  { Passkey, Totp, EmailChannel }

// added to CreateLoginRequest:
purpose: LoginPurpose,          // default session_only
autonomy: LoginAutonomy,        // default human_always
enroll: Vec<EnrollFactor>,      // default [] (empty = soft-credential only)
```

These thread through `CreateLoginRequestParams` into the durable `LoginRequestRecord` (and its
enrollment-intent sidecar) so the completion handler knows which soft and hard credentials to
establish. `LoginAutonomy` maps 1:1 onto `ah_credentials::two_factor::AutonomyLevel`.

### 1.5 Post-Login Capture and Enrollment Behavior

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ4.

On the `completed` transition (or inline during the driven login), Agent Harbor **always captures
the soft credential** produced by the session (extracting a `SessionBundle` via
[Browser-Session-Migration.md](Browser-Session-Migration.md) when the provider is not `DeviceBound`,
plus any CLI/OAuth token) and then branches on `purpose` and `enroll`:

| Selection                          | Action                                                                                                                                                                                                                                       | Stored As                                                                                                                                                                                         |
| ---------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| _(Always, on any completed login)_ | Capture portable browser state (`cookies` + `localStorage` + `IndexedDB` + `Fingerprint`) when `Migratable`; today the sealed object carries the profile metadata and cookies only (carrying `localStorage` / `IndexedDB` in it is M21 work) | The signed-in managed Agent Browser Profile, sealed as its `acct/<profile>/browser-profile` vault object (`ah-browser-profile-session/v1`, soft; §2.3) at the next `ah credentials push` / `sync` |
| `MintIssuedToken` (`purpose`)      | Run the provider's token mint; for Claude, the CDP consent mint of a `setup-token` in the signed-in profile ([§ 1.5.1](#151-m17-implementation-notes))                                                                                       | `store_minted_account` → registry account `<account>-token` (`LongLivedIssuedToken`, shared)                                                                                                      |
| `Passkey` (`enroll`)               | Drive `navigator.credentials.create()` at the provider origin via a **CDP virtual authenticator** (`WebAuthn.addVirtualAuthenticator` + `addCredential`); developer approves "add passkey"; seal `SoftTokenCredential`                       | Vault (`SecretTier::TwoFactor`, shareable hard factor)                                                                                                                                            |
| `Totp` (`enroll`)                  | Capture the TOTP seed when the developer adds/enters an authenticator during sign-in                                                                                                                                                         | `VaultTwoFactorStore`, `SecretTier::TwoFactor`                                                                                                                                                    |
| `EmailChannel` (`enroll`)          | Mint an `InboundAddress` and configure least-privilege forwarding ([Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md#hard-credential-claude-magic-link-email-channel))                                                         | `email_link.rs` channel record                                                                                                                                                                    |

After capture and any factor enrollment, Agent Harbor records the account's `CredentialKind` and
`LoginAutonomy` so `refresh.rs` either schedules unattended background renewal (`StoredFactors`) or
tracks soft-credential expiry for manual refresh (`HumanAlways`).

#### 1.5.1 M17 implementation notes

The drivers live in the open `ah-credentials` crate
([`enrollment.rs`](../crates/ah-credentials/src/enrollment.rs),
[`cdp_enrollment.rs`](../crates/ah-credentials/src/cdp_enrollment.rs)); the email-channel
registrar is the `ah credentials email-forwarding` client in `ah-cli`. Details settled by M17:

- **One intent schema.** `ah_credentials::enrollment::EnrollmentIntent` is the sidecar schema; the
  REST server writes it with `persist_intent` when it creates the login request
  (`login-enrollment-{request_id}.json`, owner-only, in the login-surface registry directory) and
  the completion driver `complete_login_enrollment` reads it with `load_intent`. The account is
  `account` when set, else the last component of `profile_path`. `autonomy` is written kebab-case
  (`stored-factors`) and also read in the contract's snake_case (`stored_factors`), the spelling the
  M16 sidecars carry.
- **Consumption.** `complete_login_enrollment` runs every requested driver and removes the sidecar
  only when all of them established their credential. A requested factor with no driver input, a
  provider refusal, or any other failure is a hard error that leaves the sidecar in place, so an
  intent is never reported as consumed while a credential is missing.
- **Passkey.** `CdpPasskeyCeremony` drives a real Chromium over `--remote-debugging-pipe` (no TCP
  debugging listener while the browser holds a fresh private key). The scope is checked before
  anything runs (`validate_provider_scope`): the origin must be a bare serialized origin (no user
  info, path or explicit default port), `https` or loopback `http`, and the RP id its host or a
  dotted parent of it, so lookalikes (`provider.example.evil.example`, `provider.example@evil…`)
  are refused. The ceremony opens the provider's passkey page (whose configured URL must be at the
  provider origin), refuses to continue unless the document it landed on is at that origin, and
  **only then** installs a CTAP2 internal virtual authenticator (`WebAuthn.addVirtualAuthenticator`),
  so no other origin ever has an authenticator to call. It lets the provider's own
  `navigator.credentials.create()` run (AH clicks the page's start control when the page contract
  names one; otherwise the developer clicks it in the visible window), waits for the provider's
  success or failure element, re-checks the origin, exports the one new credential for the RP id
  (`WebAuthn.getCredentials`, PKCS#8 private key) and removes the virtual authenticator in every
  outcome, so the browser keeps no copy. The driver adopts the key as a `SoftTokenCredential`
  (`SoftTokenCredential::from_pkcs8_der`) and seals it with `VaultTwoFactorStore::enroll_passkey`.
  `addCredential` is not used at enrollment: a WebAuthn registration creates its key inside the
  authenticator, and `addCredential` is the later unattended sign-in's step (M3). Providers that
  register a public key over an API use `MintAndRegister` instead. A factor label that already
  exists for the account is refused before any ceremony, so an enrollment never replaces a factor
  the provider may still have active. The browser runs with `--password-store=basic`, the store
  `ah desktop login-session` signs the Agent Browser Profile in with: the profile's cookies are
  encrypted under it (any other store would leave the enrollment browser signed out), and it keeps
  the browser off the OS keyring, whose unlock prompt for a locked login keyring otherwise stalls
  every http(s) navigation.
- **TOTP.** `CdpTotpSetup` reads the seed the provider's "set up an authenticator app" step shows,
  preferring the `otpauth://` URI over the displayed setup key, and only on a page at the provider
  origin (`TotpSetupPage::origin`; the code is submitted only there too). Only the SHA-1 / 6-digit / 30-second
  profile is accepted, because a seed sealed under another profile would generate codes the provider
  rejects at the next unattended sign-in. The driver **seals the seed before the provider turns TOTP
  on**, derives the confirmation code from the sealed copy through the audited
  `VaultTwoFactorStore` authenticator, submits it, and removes the sealed seed again if the provider
  refuses: the provider never enables a factor Agent Harbor has not stored. A setup key the
  developer pastes is sealed without a confirmation (`confirmed: false` in the outcome).
- **Email channel.** The driver registers the account's login mailbox through a
  `LoginMailboxRegistrar`; the production one (`LoginMailboxEnrollment`) is the same
  `POST /api/v1/login-mailboxes` call and recorded `login_mailbox_server` that
  `ah credentials email-forwarding setup --mode manual` makes
  ([Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md)). The server mints the
  `login-<token>` address; the outcome carries it once (redacted in `Debug`) so the developer can
  configure forwarding. An account that already has a mailbox is refused (`login-mailbox-exists`):
  the developer rotates it instead.
- **Issued-token mint.** `purpose: mint_issued_token` calls the `SetupTokenMinter` seam, which
  `ah credentials enroll` fills with `CdpSetupTokenMinter` (`crates/ah-cli/src/credentials/enroll_token.rs`),
  the M20 CDP consent mint. It runs **last**, after the passkey / TOTP / email drivers: it closes the
  enrollment browser (a Chromium user-data directory has one owner), attaches a second browser to the
  same signed-in profile, drives the consent page named by `--consent-url`, probes the token
  (`--probe-url`, the organization fingerprint is the only thing printed) and stores it as the registry
  account `<account>-token`, a shared `LongLivedIssuedToken` linked to the login's profile (the
  convention of `ah credentials import --mint-tokens`; the signed-in `BrowserSession` account keeps its
  own credential), sealed into the `ah-vault` when this device has one. No real provider's consent
  page is built in, so an intent with `mint_issued_token` and no `--consent-url` is refused before
  anything runs and kept. The driver reads only the expiry from what the minter returns; the minter
  hands back an empty `access_token`. The consent page contract is the mock-shaped one of
  [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md) § CDP-Attached Consent Mint; a real
  provider's page may differ and is part of the gated live acceptance.
- **Entry point.** The REST `completed` transition no longer records anything for the intent (the
  M16 placeholder that fabricated a credential record is gone): it keeps the sidecar and its
  response message names `ah credentials enroll --request <id>`. The drivers need the fleet vault
  passphrase and a window the developer watches, which the server has neither, so they run in the
  CLI on the host that holds the account's Agent Browser Profile — the same split as the M23
  forwarding playbooks and the M20 mints. `ah credentials enroll` loads the intent, resolves the
  profile (`profile_path`: an absolute path, a `~/` path or a profile name) and its Chromium data
  (`<profile>/browsers/chromium`, the directory the login session signed in), launches the browser
  over it **visibly** (`--headless` is accepted only when every page is on a loopback mock, the M23
  visible-window rule, `check_window_policy`), and runs `complete_login_enrollment`. The provider's
  pages are described by a page-contract file (`--pages`, JSON with `passkey` and `totp` members);
  shipped real-provider contracts are part of the gated M15 acceptance. An intent with
  `purpose: mint_issued_token` also needs `--consent-url` (and optionally `--probe-url`).
- **Progress and retries.** Every driver input is checked before any driver runs. After each
  factor is established the sidecar is rewritten without it, so a failure later in the list leaves
  only the missing factors for the retry (no second passkey at the provider), and the command exits
  non-zero naming the failure; nothing printed carries a seed, a key or a code.

#### 1.5.2 WebUI enrollment step (M13)

After an Add-account login completes with a pending enrollment, the Credentials page shows an
**enrollment step**. Design decision: **the page shows the command and polls; it does not start the
ceremonies.** Reasons:

- The ceremonies need three things only the host holding the account's Agent Browser Profile has:
  the profile's Chromium data, the fleet vault passphrase, and a window the developer is watching
  (passkey and authenticator prompts, step-up approvals). The AH server may be remote and holds
  none of them; a WebUI viewer may be on another machine.
- A REST route that spawned `ah credentials enroll` would add a "run a local process, with the
  vault unlocked, on behalf of a browser tab" capability. Keeping the start of a ceremony on the
  developer's own terminal keeps "operator present" a fact, not a claim, and adds no new attack
  surface to the REST server. A later convenience route for a same-host owner is possible but is
  not needed to make the flow usable end to end.

So the step displays `ah credentials enroll --request <id>` (with a copy button, and a note of the
extra flags the pending credentials need: `--pages`, `--totp-key-stdin`, `--server`,
`--consent-url`) and live-polls
`GET /api/v1/login-requests/{id}/enrollment`:

```jsonc
{
  "requestId": "018f...",
  "state": "pending", // none | pending | complete
  "provider": "claude",
  "command": "ah credentials enroll --request 018f...", // absent unless pending
  "factors": [
    { "factor": "passkey", "status": "established" }, // passkey | totp | email_channel | setup_token
    { "factor": "totp", "status": "failed" }, // pending | established | failed
    { "factor": "setup_token", "status": "pending" },
  ],
}
```

- **Metadata only.** The response carries factor kinds and states and nothing else: never a seed,
  a code, a key, a token, a credential id or a mailbox address. Its source is the progress record
  `login-enrollment-progress-{request_id}.json` (`ah_credentials::enrollment_progress`), written
  owner-only beside the intent sidecar: the REST server creates it all-pending with the request,
  and `complete_login_enrollment` marks each factor established as its driver succeeds and `failed`
  (kind only, no message) when it errors; a retry that succeeds clears the failure. The intent
  sidecar cannot serve this purpose: it shrinks as factors are established and is removed at the
  end.
- **Owner scoping.** The request is fetched through the tenant-scoped login-request store (another
  tenant gets `404`, as for `/surface`), and a progress record naming a different owner is served
  as `none`. A request with no recorded enrollment answers `state: none` with no factors.
- **Rendering.** `webui/shared/src/viewmodel/enrollment-vm.ts` projects the response to the render
  model: known factor kinds and states only, and a command is shown (and copyable) only if it is
  exactly `ah credentials enroll --request <id>` (the server's decimal login-request id), so a malformed answer cannot put shell text in
  front of the developer. The page polls every two seconds while `pending`, refreshes the account
  list when the enrollment completes, and on a reload shows the most recent completed login of the
  last day whose enrollment is still pending.

### 1.6 Multi-Profile Personal Browser Onboarding & Batch Automation

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ4, CRED-AREQ9.

Power users frequently maintain many LLM subscriptions isolated across distinct personal browser
profiles (`Default`, `Profile 1`, `Profile 2`, … in Chrome, Brave, Edge, Arc, or Firefox) before
installing Agent Harbor. Rather than running interactive cold-start logins for each account, Agent
Harbor provides a **multi-profile discovery and batch onboarding** flow (`ah credentials scan
--browsers`, `ah credentials import --from-browser`, and the WebUI "Import from browser" wizard):

1. **Multi-profile discovery:** Enumerates all personal browser profiles with human display names
   and signed-in browser emails (`Local State` `profile.info_cache`, `Preferences` `account_info`,
   `profiles.ini`), detects active AI provider sessions (`claude.ai`, `chatgpt.com`, `cursor.com`,
   `x.com`, `gemini.google.com`), and identifies co-located web-mail sessions (`mail.google.com`,
   `outlook.office.com`, `app.fastmail.com`, `mail.proton.me`) in the same profile
   ([Browser-Session-Migration.md § Multi-Profile Personal Browser Discovery](Browser-Session-Migration.md#multi-profile-personal-browser-discovery)).
2. **1:1 account + managed-profile vault capture:** Each selected `(browser_profile, provider)`
   pair creates a dedicated Agent Harbor account (`<provider>-<profile-slug>`, a `BrowserSession`)
   and isolated Agent Browser Profile (`~/.local/share/agent-browser-profiles/<account-slug>/`),
   preventing multiple personal profiles from overwriting a single `default` profile. Each
   `Migratable` `SessionBundle` is decrypted and its cookies are written into the pair's managed
   profile. Only Chromium `v10` cookies are decrypted today: on macOS the browser's Safe Storage key
   is read from the login Keychain once per run and cached (`AH_CHROME_SAFE_STORAGE_PASSWORD`
   overrides it), and Linux `v10` cookies use Chromium's fixed basic key. Linux `v11` (Secret
   Service / KWallet) cookies, all Windows Chromium cookies (DPAPI), Safari stores and
   `localStorage` are not imported yet. The profile is sealed into the vault as its
   `acct/<account-slug>/browser-profile` object (`ah-browser-profile-session/v1`, the one sealed form
   of a browser session; §2.3) right away when the vault unlocks, else at the next
   `ah credentials push`. `--refresh` re-reads each recorded `sourceBrowserProfile` and re-seals it.
3. **Batch soft-credential token minting (`--mint-tokens`):** For each newly imported `claude`
   pair, strictly one profile at a time, Agent Harbor starts a browser on that pair's own managed
   profile and drives the provider's OAuth consent page over CDP
   ([Credential-Minting-and-Sync.md § CDP-Attached Consent Mint (CM3)](Credential-Minting-and-Sync.md#cdp-attached-consent-mint-cm3))
   directly over the already-authenticated cookies, without prompting for passwords or 2FA. Each
   issued token is probed and stored as the `LongLivedIssuedToken` account `<account-slug>-token`
   (~1 year, linked to the profile, sealed into the vault right away when it unlocks, else at the
   next `ah credentials push`); a second
   profile of the same organization is reported `duplicate-org` and not stored. No real provider's
   consent page is built in, so `--mint-tokens` needs `--consent-url` (or `AH_MINT_CONSENT_URL`).
   `chatgpt` pairs are reported
   `skipped` until `codex login` (`RotatingToken`) has a verified consent contract
   ([Credential-Minting-and-Sync.md § Syncing Existing Browser Profiles and Batch Multi-Account Onboarding](Credential-Minting-and-Sync.md#syncing-existing-browser-profiles-and-batch-multi-account-onboarding)).
4. **Batch hard-credential email-forwarding setup (`--setup-email-forwarding`, planned):** For
   imported Claude accounts where the developer opts into `LoginAutonomy::StoredFactors`
   (`EnrollFactor::EmailChannel`), Agent Harbor mints a dedicated `InboundAddress`
   (`{slug}.login-<token>@mail.agent-harbor.com`), opens a `ForwardingSetupSession` that
   auto-consumes the mail provider's forwarding-confirmation email, and runs the **two-tier
   automated forwarding setup**
   ([Email-Login-Link-Forwarding.md § Automated Forwarding Setup Across Email Providers](Email-Login-Link-Forwarding.md#automated-forwarding-setup-across-email-providers)):
   - **Tier 1 (Shipped deterministic playbooks):** Ready-to-use `ah browser` / API automation for
     Consumer Gmail (`ah browser` registers `<inbound>` in Gmail Forwarding and POP/IMAP settings to
     bypass Google's Workspace-only API restriction, `ForwardingSetupSession` auto-confirms, global
     forwarding stays disabled, and `#settings/filters` or `gmail.settings.basic` creates the
     `from:mail.anthropic.com` filter), Google Workspace, Outlook/M365, Fastmail, and Proton Mail.
   - **Tier 2 (Agent-driven interactive automation via `ah browser` + `ah desktop`):** For custom
     domains, regional web-mail, or desktop mail clients (web-mail only today; whether desktop
     clients get an `ah desktop` surface is undecided), an interactive setup agent drives the live
     UI in a user-visible window, yields only for human step-up auth (2FA/passkey/password),
     consumes the confirmation code from `ForwardingSetupSession`, and runs a mandatory scope &
     delivery verification gate before enabling `LoginAutonomy::StoredFactors`.

---

## Part 2 — Credential Transfer (Local → Remote Server / Platform)

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ6, CRED-AREQ9.

### 2.1 Goal

A developer signs in and mints/captures soft credentials (and optionally enrolls hard credentials)
on a **local** Agent Harbor instance (their workstation, with a real browser), then **transfers**
the sealed material to a **remote Agent Harbor server or hosted platform** so remote executors can
start sessions immediately without running a cold-start login ceremony.

### 2.2 What Transfers, and How Each Kind Is Handled

| Credential / Factor Kind                          | Tier | Transferable?                                | Behavior & Rationale                                                                                                                                                                                                                                                                                                                                                   |
| ------------------------------------------------- | ---- | -------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `StaticKey`, `LongLivedIssuedToken`               | Soft | **✓ Shareable (default)**                    | One sealed object, valid fleet-wide; warms CLI and API sessions on the remote server immediately.                                                                                                                                                                                                                                                                      |
| `BrowserSession` (`SessionBundle`, `Migratable`)  | Soft | **✓ Shareable (default)**                    | Portable session bundle ([Browser-Session-Migration.md](Browser-Session-Migration.md)); warms the remote browser profile so web/chat sessions launch immediately without a login flow.                                                                                                                                                                                 |
| `TOTP seed`, `SoftTokenCredential`, email chan.   | Hard | **✓ Shareable factors (default if present)** | Optional background renewal factors; let the remote server re-authenticate unattended when the synced soft credential expires.                                                                                                                                                                                                                                         |
| `RotatingToken` (Codex `auth.json`, OAuth)        | Soft | **⚠ Handover only (`--include-rotating`)**  | Never sealed for every device, whether imported, minted or added, and never shared with a team (Remote-LLM-Proxy Q59, Q61), to prevent concurrent refresh on two executors; `--include-rotating` hands one only to the remote LLM proxy host and refuses it without one (Q50). A planned `.ahc` export of one must move it (retire the exporting copy), never copy it. |
| `BrowserSession` (`SessionBundle`, `DeviceBound`) | Soft | **✗ Never transferable (refused)**           | DBSC-bound sessions (e.g., Google/Gemini) are structurally refused at export with a recorded `DroppedItem` reason; the target server must authenticate directly.                                                                                                                                                                                                       |

### 2.3 Transfer Envelope

Transfer uses sealed, versioned vault envelopes (never plaintext on the wire):

- **Blind-relay sync (`ah credentials push` / `pull` / `sync`):** seals each registry entry into a
  `RegistryVaultPayload` (`ah-registry-credential/v1`), each managed browser profile's session
  cookies into the profile object (`ah-browser-profile-session/v1`; there is no separate
  `browser-session` object) and each enrolled hard factor into an `ah-factor-credential/v1` object
  (`acct/<account>/2fa-<label>`), all under the vault's DEK/UMK and uploads ciphertext via `PUT /api/v1/vault/objects/{id}`
  ([Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md#registry--vault-bridge-and-cross-executor-sync)).
- **Standalone transfer bundle (`.ahc`, ☐ Planned H4):** a single sealed file
  `{schemaVersion, source, items[]}` re-encrypted under a transfer key where each item carries
  `{account, provider, kind, payload, sessionBundle?, factors[]}` for offline or cross-vault
  `export` / `import`.

### 2.4 CLI Flow

Terminal syntax and options for `ah credentials push`, `pull`, `sync`, and planned `export` /
`import` are defined in [CLI/credentials.md](CLI/credentials.md). Key behavioral invariants:

- `ah credentials push [--server <NAME|URL>] [--include-rotating] [--dry-run]` reconciles the local
  registry into the vault and uploads sealed soft credentials (`LongLivedIssuedToken`, `StaticKey`,
  `Migratable` `SessionBundle`; never a `RotatingToken`, which only a handover moves) plus enrolled hard factors to
  the target server.
- `--dry-run` previews each account, its `CredentialKind`, whether it will transfer or be skipped
  (e.g., a `RotatingToken` kept on the device or a `DeviceBound` session), and any warnings, without
  mutating local or remote state.

### 2.5 UI Flow

In **Portal → Credentials**, each connected account card exposes a **"Push to platform ⇡"** action,
plus a bulk **"Push accounts to platform"** button:

1. Select account(s) → **Push to platform**.
2. A sheet renders the **transfer preview** (`--dry-run` result): per account, the soft credential
   (token and/or portable browser session) and any enrolled hard factors that will transfer, an
   opt-in toggle with warning for `RotatingToken` handoff, and any structural refusals ("Google
   session is device-bound — the target server will ask you to sign in there").
3. Choose or confirm the **destination server** (saved `[servers.<name>]` entries, or add one) and
   authenticate.
4. Confirm → progress → result summary (landed / skipped / refused per item).

### 2.6 Security & Audit

- Envelopes are sealed end-to-end; neither the blind relay nor a `.ahc` bundle ever exposes
  plaintext credentials on the wire.
- Every export, push, and import emits an audit event recording the actor, accounts, credential
  kinds, and outcome. _As implemented (M21):_ the per-credential outcome report is the push/pull record,
  and every decryption of an enrolled factor for sealing emits the `two_factor_secret_decrypted`
  event (target `ah_audit`: provider, factor kind, account, response id; never the secret). A
  per-push summary event naming the actor is not yet emitted.
- `DeviceBound` (DBSC) browser sessions are **structurally excluded** — the export/migration path
  refuses them and records the `DroppedItem` reason.
- `RotatingToken` credentials are never sealed for every device, whether minted, added or
  imported (Remote-LLM-Proxy Q59), and never shared with a team (Q61); `--include-rotating` only
  hands one over to the remote LLM proxy host, and refuses it without one (Q50). `mint`, `add`
  and `import` print `rotating_credential_warning`, so a developer never inadvertently splits a
  rotating lineage across two concurrently active executors.

## Planned Changes

Tracked in
[`milestones/Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org):

- ◐ **M17 (H3)**: Post-login enrollment drivers in the open crates. Done (hermetic): CDP
  virtual-authenticator passkey registration (`SoftTokenCredential`), TOTP seed capture during
  sign-in (`VaultTwoFactorStore`), and `InboundAddress` email-channel registration through the M23
  login-mailbox route, run by `ah credentials enroll --request <id>` after the login completes
  ([§ 1.5.1](#151-m17-implementation-notes)). Remaining: real-provider page contracts (passkey, authenticator and consent pages are mock-shaped)
  and acceptance (M15); the setup-token mint is wired to the M20 consent mint (hermetic only).
- ◐ **M20**: Done (hermetic): multi-profile personal browser discovery
  (`ah credentials scan --browsers`: `Local State` / `Preferences` metadata, co-located web-mail
  detection), the 1:1 account + managed-profile import sealed as each profile's
  `acct/<profile>/browser-profile` object (`import --from-browser`, `--all-profiles`,
  `--refresh`), decryption of Chromium `v10` cookies (the macOS Safe Storage key, read once per run,
  and Linux's fixed basic key), and batch
  `claude` token minting through the CDP consent driver on each managed profile
  (`--mint-tokens`). Remaining: `localStorage` / `IndexedDB` capture (sealed by M21), Linux `v11`
  cookies, all Windows Chromium cookies (DPAPI) and Safari, the `codex login` mint, `--setup-email-forwarding`, a
  built-in real-provider consent page and the live workstation verification.
- ◐ **M23**: Done (hermetic): two-tier automated email magic-link forwarding setup through
  `ah credentials email-forwarding setup` — `ForwardingSetupSession` inbound auto-confirmation,
  Tier-1 deterministic playbooks (Consumer Gmail browser-UI + `gmail.settings.basic` API, Google
  Workspace, Outlook/M365, Fastmail, Proton Mail; Yahoo Mail refuses real accounts until its
  forward path is confirmed live), the Tier-2 interactive agent on web-mail
  (`--mode agent-interactive`), and the manual and IMAP-read fallbacks. Remaining: live
  verification against real accounts, the hosted inbound adapter (Inbound Email M6, M7),
  `--mode auto`, the open CM5 follow-ups, and whether native desktop mail clients get an
  `ah desktop` surface.
- ☐ **H4**: Standalone `.ahc` bundle `ah credentials export` / `import` CLI subcommands and the
  WebUI "Push to platform ⇡" transfer-preview sheet.
- ☐ **M15 (H5)**: Gated live-provider verification confirming per-provider non-attested
  soft-passkey acceptance and cross-executor `SessionBundle` migration.

---

## Implementation

- [`crates/ah-credentials/src/enrollment.rs`](../crates/ah-credentials/src/enrollment.rs): the
  enrollment-intent sidecar schema (`EnrollmentIntent`, `persist_intent`, `load_intent`), the
  completion driver (`complete_login_enrollment`, `perform_enrollment`) and its seams
  (`PasskeyCeremony`, `TotpSetupCeremony`, `LoginMailboxRegistrar`, `SetupTokenMinter`).
- [`crates/ah-credentials/src/cdp_enrollment.rs`](../crates/ah-credentials/src/cdp_enrollment.rs):
  the CDP-driven Chromium (`CdpBrowser`), `CdpPasskeyCeremony` and `CdpTotpSetup`.
- [`crates/ah-cli/src/credentials/enroll.rs`](../crates/ah-cli/src/credentials/enroll.rs):
  `ah credentials enroll --request <id>`, the production entry point of the drivers.
- [`crates/ah-cli/src/credentials/email_forwarding.rs`](../crates/ah-cli/src/credentials/email_forwarding.rs):
  `LoginMailboxEnrollment`, the email-channel registrar over the M23 login-mailbox route.
- [`crates/ah-cli/src/credentials/enroll.rs`](../crates/ah-cli/src/credentials/enroll.rs):
  `ah credentials enroll --request <id>`, the production entry point of the drivers.
- [`crates/ah-rest-server/src/handlers/login.rs`](../crates/ah-rest-server/src/handlers/login.rs):
  `GET /api/v1/login-capabilities/{provider}` and request-scoped enrollment-intent persistence.
- [`crates/ah-cred-test-server/src/enrollment.rs`](../crates/ah-cred-test-server/src/enrollment.rs):
  the mock relying party's account sign-in, authenticator-app setup and passkey registration pages.
- [`crates/ah-cli/src/credentials/vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs)
  and [`crates/ah-cli/src/credentials/sync.rs`](../crates/ah-cli/src/credentials/sync.rs):
  registry ⇄ vault sealing, `push` / `pull` / `sync`, and `--include-rotating` opt-in gating.
- [`crates/browser-credentials-migration/src/session.rs`](../crates/browser-credentials-migration/src/session.rs):
  `SessionBundle`, `detect_migratability`, `DeviceBoundPolicy`, and `plan_migration`.

## Key Integration Tests

- [`crates/ah-credentials/tests/enrollment_m17.rs`](../crates/ah-credentials/tests/enrollment_m17.rs):
  passkey enrollment through a real Chromium's CDP virtual authenticator, sealed and then verified
  by the mock RP (`test_passkey_enrollment_seals_a_soft_token_credential`), TOTP seed capture during
  sign-in accepted by a later sign-in (`test_totp_seed_captured_during_sign_in_is_stored`), and the
  refusal paths that keep the intent unconsumed.
- [`crates/ah-cli/tests/credential_enrollment_m17.rs`](../crates/ah-cli/tests/credential_enrollment_m17.rs):
  the production entry point: a login request created and completed over the REST routes, then
  `ah credentials enroll` seals a passkey and a TOTP seed in a real Chromium over the signed-in
  profile, both accepted by the mock RP afterwards
  (`test_enroll_command_seals_a_passkey_and_a_totp_seed`); a refused ceremony keeps the intent
  (`test_enroll_command_failed_ceremony_keeps_the_intent`); the email channel registers the
  account's login mailbox and login mail to it reaches the account
  (`test_email_enrollment_mints_an_inbound_address`).

- [`crates/ah-cli/tests/vault_sync_e2e.rs`](../crates/ah-cli/tests/vault_sync_e2e.rs): verifies
  local-to-remote credential push and pull through the blind relay.
- [`crates/browser-credentials-migration/tests/session_migration.rs`](../crates/browser-credentials-migration/tests/session_migration.rs):
  verifies `Migratable` `SessionBundle` transfer across executors and structural refusal of
  `DeviceBound` (DBSC) sessions.
- [`crates/ah-cli/tests/credentials_sync_policy_m21.rs`](../crates/ah-cli/tests/credentials_sync_policy_m21.rs):
  M21 tier policy through the real `ah-rest-server` relay -- an issued token, a static key, an
  `import --from-browser` session and an enrolled TOTP factor round-trip push to pull into the
  target registry, vault, Agent Browser Profile and factor store; device-bound sessions are
  refused on push and on pull with recorded dropped items; imported rotating logins stay local
  and `--include-rotating` refuses them when no LLM proxy host can take them (Q50).
- [`crates/ah-rest-server/tests/vault_objects_relay.rs`](../crates/ah-rest-server/tests/vault_objects_relay.rs):
  the open server relays vault objects blind (verbatim opaque ciphertext, owner scoping, optimistic
  concurrency).
