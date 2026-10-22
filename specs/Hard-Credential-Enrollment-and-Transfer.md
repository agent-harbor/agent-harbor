---
title: Hard-Credential Enrollment & Credential Transfer
status: Draft
last_updated: 2026-10-15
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

| Component                                                                      | Status | Notes                                                                                                                                                                                                                                                                                                                                                                                  |
| ------------------------------------------------------------------------------ | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /api/v1/login-capabilities/{provider}` and per-provider table             | ✓      | [`enrollment.rs`](../crates/ah-credentials/src/enrollment.rs), [`handlers/login.rs`](../crates/ah-rest-server/src/handlers/login.rs) (M16)                                                                                                                                                                                                                                             |
| `CreateLoginRequest` contract (`purpose`, `autonomy`, `enroll`)                | ✓      | [`ah-rest-api-contract`](../crates/ah-rest-api-contract), persisted per login request (M16)                                                                                                                                                                                                                                                                                            |
| WebUI Add-account consent step and progressive method picker                   | ✓      | Benefit headline, keep-signed-in toggle, Advanced method picker, transparency expander, Google DBSC notice (M16)                                                                                                                                                                                                                                                                       |
| Vault-bridge `ah credentials push` / `pull` / `sync`                           | ✓      | [`vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs), [`sync.rs`](../crates/ah-cli/src/credentials/sync.rs); M21 adds the tier policy ([`sync_policy.rs`](../crates/ah-cli/src/credentials/sync_policy.rs)): DBSC refusal, enrolled hard-factor objects, per-credential outcomes. `--dry-run` still previews object versions only, not the per-credential plan of 2.4 |
| Post-login hard-credential enrollment drivers (`Passkey`, `Totp`, email)       | ☐      | Planned (M17): CDP virtual-authenticator passkey registration, inline TOTP seed capture, `InboundAddress` mint, post-login `setup-token` mint                                                                                                                                                                                                                                          |
| Multi-profile personal browser discovery, 1:1 vault sealing & batch token mint | ☐      | Planned (M20): `Local State` / `Preferences` metadata, 1:1 account + `SessionBundle` vault seal, batch `--mint-tokens`                                                                                                                                                                                                                                                                 |
| Automated email magic-link forwarding setup (Tier-1 playbooks + Tier-2 agent)  | ☐      | Planned (M23): `ForwardingSetupSession` auto-confirmation, shipped Gmail/M365/Fastmail/Proton playbooks, interactive `ah browser`/`desktop` agent                                                                                                                                                                                                                                      |
| Standalone `.ahc` bundle `export` / `import` and WebUI "Push to platform"      | ☐      | Planned (H4)                                                                                                                                                                                                                                                                                                                                                                           |

---

## Part 1 — Soft-Credential Capture & Hard-Credential Enrollment

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ4, CRED-AREQ9.

### 1.1 Principle: Warm Soft Credentials First, Optional Hard Credentials for Unattended Renewal

Every sign-in produces a **soft credential** that serves agent runs and browser-chat sessions
immediately until it expires. Enrolling a **hard credential** is a separate, optional grant that
lets Agent Harbor re-authenticate unattended when the soft credential expires:

| Artifact Agent Harbor can hold                           | Tier | `CredentialKind` / Store                  | Role in lifecycle                                                                                  |
| -------------------------------------------------------- | ---- | ----------------------------------------- | -------------------------------------------------------------------------------------------------- |
| Long-lived issued token (API key, Claude `setup-token`)  | Soft | `LongLivedIssuedToken` (shared)           | **Serving credential** — warms CLI/API sessions fleet-wide for months (~1yr for `setup-token`)     |
| Portable browser session (`SessionBundle`, `Migratable`) | Soft | `BrowserSession` (`browser-session`)      | **Serving credential** — warms browser/chat sessions immediately across executors without re-login |
| Rotating OAuth token (`auth.json`, OAuth refresh token)  | Soft | `RotatingToken` (executor-scoped/handoff) | **Serving credential** — serves one active executor lineage; transferable on opt-in handoff        |
| TOTP seed                                                | Hard | `SecretTier::TwoFactor`                   | **Unattended renewal** — generates 2FA codes during background re-login                            |
| AH-managed soft-passkey (non-attested)                   | Hard | `SoftTokenCredential` (vault-sealed)      | **Unattended renewal** — completes WebAuthn login at the provider origin via CDP                   |
| Email inbox channel (scoped forwarding / mailbox read)   | Hard | `InboundAddress` (`email_link.rs`)        | **Unattended renewal** — consumes magic-links / email OTPs during background re-login              |
| Hardware/platform passkey, push-approval, DBSC session   | —    | not holdable / not migratable             | **Human-always** — escalates to the developer via `LoginRequest`                                   |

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

| Selection                          | Action                                                                                                                                                                                                                 | Stored As                                              |
| ---------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| _(Always, on any completed login)_ | Capture portable browser state (`cookies` + `localStorage` + `IndexedDB` + `Fingerprint`) when `Migratable`                                                                                                            | `SessionBundle` (`browser-session` vault object, soft) |
| `MintIssuedToken` (`purpose`)      | Run the provider's token mint (e.g., `claude setup-token`)                                                                                                                                                             | `store_shared_setup_token` → `LongLivedIssuedToken`    |
| `Passkey` (`enroll`)               | Drive `navigator.credentials.create()` at the provider origin via a **CDP virtual authenticator** (`WebAuthn.addVirtualAuthenticator` + `addCredential`); developer approves "add passkey"; seal `SoftTokenCredential` | Vault (`SecretTier::TwoFactor`, shareable hard factor) |
| `Totp` (`enroll`)                  | Capture the TOTP seed when the developer adds/enters an authenticator during sign-in                                                                                                                                   | `VaultTwoFactorStore`, `SecretTier::TwoFactor`         |
| `EmailChannel` (`enroll`)          | Mint an `InboundAddress` and configure least-privilege forwarding ([Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md#hard-credential-claude-magic-link-email-channel))                                   | `email_link.rs` channel record                         |

After capture and any factor enrollment, Agent Harbor records the account's `CredentialKind` and
`LoginAutonomy` so `refresh.rs` either schedules unattended background renewal (`StoredFactors`) or
tracks soft-credential expiry for manual refresh (`HumanAlways`).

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
2. **1:1 account + `SessionBundle` vault capture:** Each selected `(browser_profile, provider)`
   pair creates a dedicated Agent Harbor account (`<provider>-<profile-slug>`) and isolated Agent
   Browser Profile (`~/.local/share/agent-browser-profiles/<account-slug>/`), preventing multiple
   personal profiles from overwriting a single `default` profile. The OS browser keystore (`"Chrome
Safe Storage"` / Linux Secret Service) is unlocked **once per browser installation** and reused
   across all selected profiles to extract and seal each `Migratable` `SessionBundle` into the
   vault (`browser-session`).
3. **Batch soft-credential token minting (`--mint-tokens`):** Launches `ah browser` against each
   migrated Agent Browser Profile and drives `claude setup-token` (`LongLivedIssuedToken`, ~1 year)
   or `codex login` (`RotatingToken`) OAuth consent directly over the already-authenticated cookies
   without prompting for passwords or 2FA
   ([Credential-Minting-and-Sync.md § Syncing Existing Browser Profiles and Batch Multi-Account Onboarding](Credential-Minting-and-Sync.md#syncing-existing-browser-profiles-and-batch-multi-account-onboarding)).
4. **Batch hard-credential email-forwarding setup (`--setup-email-forwarding`):** For imported
   Claude accounts where the developer opts into `LoginAutonomy::StoredFactors`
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
     domains, regional web-mail, or desktop mail clients, an interactive setup agent drives the live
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

| Credential / Factor Kind                          | Tier | Transferable?                                | Behavior & Rationale                                                                                                                                                                                              |
| ------------------------------------------------- | ---- | -------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `StaticKey`, `LongLivedIssuedToken`               | Soft | **✓ Shareable (default)**                    | One sealed object, valid fleet-wide; warms CLI and API sessions on the remote server immediately.                                                                                                                 |
| `BrowserSession` (`SessionBundle`, `Migratable`)  | Soft | **✓ Shareable (default)**                    | Portable session bundle ([Browser-Session-Migration.md](Browser-Session-Migration.md)); warms the remote browser profile so web/chat sessions launch immediately without a login flow.                            |
| `TOTP seed`, `SoftTokenCredential`, email chan.   | Hard | **✓ Shareable factors (default if present)** | Optional background renewal factors; let the remote server re-authenticate unattended when the synced soft credential expires.                                                                                    |
| `RotatingToken` (Codex `auth.json`, OAuth)        | Soft | **⚠ Opt-in handoff (`--include-rotating`)** | Skipped by default in bulk transfer to prevent accidental concurrent refresh on two active executors; allowed on explicit opt-in with `rotating_credential_warning` for workstation-mint → single-server handoff. |
| `BrowserSession` (`SessionBundle`, `DeviceBound`) | Soft | **✗ Never transferable (refused)**           | DBSC-bound sessions (e.g., Google/Gemini) are structurally refused at export with a recorded `DroppedItem` reason; the target server must authenticate directly.                                                  |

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
  `Migratable` `SessionBundle`, and opted-in `RotatingToken` entries) plus enrolled hard factors to
  the target server.
- `--dry-run` previews each account, its `CredentialKind`, whether it will transfer or be skipped
  (e.g., an un-opted-in `RotatingToken` or a `DeviceBound` session), and any warnings, without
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
- `RotatingToken` credentials are excluded from default bulk sync and require explicit opt-in
  (minting/importing on a vault-enrolled device or `--include-rotating`), always accompanied by
  `rotating_credential_warning` so a developer never inadvertently splits a rotating lineage across
  two concurrently active executors.

## Planned Changes

Tracked in
[`milestones/Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org):

- ☐ **M17 (H3)**: Post-login enrollment drivers in the open crates — CDP virtual-authenticator
  passkey registration (`SoftTokenCredential`), inline TOTP seed capture (`VaultTwoFactorStore`),
  `InboundAddress` email-channel minting, and post-login `setup-token` minting.
- ☐ **M20**: Multi-profile personal browser discovery (`Local State` / `Preferences` metadata,
  co-located web-mail detection), 1:1 account + `SessionBundle` vault sealing, single-prompt
  OS-keystore decryption, and batch profile-driven CLI token minting (`--mint-tokens`).
- ☐ **M23**: Two-tier automated email magic-link forwarding setup — `ForwardingSetupSession`
  inbound auto-confirmation, Tier-1 deterministic playbooks (Consumer Gmail browser-UI +
  `gmail.settings.basic` API, Google Workspace, Outlook/M365, Fastmail, Proton Mail), and Tier-2
  interactive `ah browser` / `ah desktop` agent-driven fallback.
- ☐ **H4**: Standalone `.ahc` bundle `ah credentials export` / `import` CLI subcommands and the
  WebUI "Push to platform ⇡" transfer-preview sheet.
- ☐ **M15 (H5)**: Gated live-provider verification confirming per-provider non-attested
  soft-passkey acceptance and cross-executor `SessionBundle` migration.

---

## Implementation

- [`crates/ah-credentials/src/enrollment.rs`](../crates/ah-credentials/src/enrollment.rs):
  `LoginPurpose`, `LoginAutonomy`, `EnrollFactor`, `ProviderLoginCapabilities`, and the per-provider
  capability matrix.
- [`crates/ah-rest-server/src/handlers/login.rs`](../crates/ah-rest-server/src/handlers/login.rs):
  `GET /api/v1/login-capabilities/{provider}` and request-scoped enrollment-intent persistence.
- [`crates/ah-cli/src/credentials/vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs)
  and [`crates/ah-cli/src/credentials/sync.rs`](../crates/ah-cli/src/credentials/sync.rs):
  registry ⇄ vault sealing, `push` / `pull` / `sync`, and `--include-rotating` opt-in gating.
- [`crates/browser-credentials-migration/src/session.rs`](../crates/browser-credentials-migration/src/session.rs):
  `SessionBundle`, `detect_migratability`, `DeviceBoundPolicy`, and `plan_migration`.

## Key Integration Tests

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
  until `--include-rotating`.
- [`crates/ah-rest-server/tests/vault_objects_relay.rs`](../crates/ah-rest-server/tests/vault_objects_relay.rs):
  the open server relays vault objects blind (verbatim opaque ciphertext, owner scoping, optimistic
  concurrency).
