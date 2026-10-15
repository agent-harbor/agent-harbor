---
title: Hard-Credential Enrollment & Credential Transfer
status: Draft
last_updated: 2026-10-01
related:
  - Credential-Automation.md
  - Credential-Automation-Discovery.md
  - Interactive-Login-Requests.md
  - Email-Login-Link-Forwarding.md
  - Credentials-Management.md
---

# Hard-Credential Enrollment & Credential Transfer

This spec defines two user-facing additions to the credential-automation campaign:

1. **Hard-credential enrollment at Add-account time** — the WebUI "Add account" flow
   gains a short, benefit-led consent step (checkboxes) that controls whether Agent
   Harbor should establish **hard credentials** for unattended re-authentication, and
   which factor it uses. Drives the post-login enrollment of a soft-passkey / TOTP seed /
   email channel / long-lived issued token.
2. **Credential transfer, local → platform** — CLI and UI flows to move captured
   credentials (tokens, cookies/session bundles, and the hard-credential factors) from a
   **local** Agent Harbor instance to the **Agent Harbor platform** (a remote server), so
   a user who logged in on their workstation can push the result to the hosted fleet.

The design rests on the Phase-0 findings in
[Credential-Automation-Discovery.md](Credential-Automation-Discovery.md) (which factors
reduce to unattended, per provider) and the factor primitives already in `ah-credentials`
(`two_factor.rs`, `email_link.rs`, `login_driver.rs`) and `ah-authenticator`
(`SoftTokenCredential`).

---

## Part 1 — Hard-credential enrollment

### 1.1 Principle: outcomes, not mechanisms

The session cookie is **not** the credential — it expires and is device-bound
(`CredentialKind::BrowserSession`). The **hard credential** is whatever lets AH
re-authenticate unattended when the session dies, and it is provider-specific:

| Factor AH can hold                                      | `CredentialKind` / store        | Unattended re-auth                              |
| ------------------------------------------------------- | ------------------------------- | ----------------------------------------------- |
| TOTP seed                                               | `TwoFactor` vault tier          | ✓ generates codes                               |
| AH-managed soft-passkey (non-attested)                  | vault-sealed private key        | ✓ where the provider accepts a software passkey |
| Email inbox channel (scoped forwarding / mailbox read)  | channel (`InboundAddress`)      | ✓ for magic-links / email OTP                   |
| Long-lived issued token (API key, Claude `setup-token`) | `LongLivedIssuedToken` (shared) | ✓ (skips the browser login)                     |
| Hardware/platform passkey, push-approval                | not holdable                    | ✗ — always human                                |

**Users never see those terms.** They see _what their agents gain_ and _what access they
grant_. The underlying factor is chosen by AH from the per-provider capability map and
disclosed only in a "what this means" expander.

### 1.2 Per-provider capability descriptor (the data behind the UI)

The WebUI renders the consent step from a per-provider descriptor served by the API, so
copy and available options are **data, not hardcoded UI**. Served by
`GET /api/v1/login-capabilities/{provider}`:

```jsonc
{
  "provider": "chatgpt",
  // Benefit bullets shown under the headline (editable catalog, provider-specific).
  "benefits": ["Deep Research", "Pro models", "Projects", "your plan's limits"],
  // The "keep signed in automatically" grant.
  "keepSignedIn": {
    "available": true,
    "methods": ["passkey", "totp"], // ordered by preference; [] when unavailable
    "default": "passkey",
  },
  // The "mint a long-lived token" grant.
  "issuedToken": { "available": false },
  // Shown when a grant is not possible (e.g. Google/DBSC): a plain-language notice.
  "notice": null,
  // Default autonomy level when "keep signed in" is checked.
  "defaultAutonomy": "stored_factors",
}
```

Provider matrix (initial; from Discovery D2):

| provider  | benefits (example)                       | keepSignedIn.methods | issuedToken                          | notice                                                                                                                                                           |
| --------- | ---------------------------------------- | -------------------- | ------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `chatgpt` | Deep Research, Pro models, Projects      | `[passkey, totp]`    | —                                    | —                                                                                                                                                                |
| `claude`  | Claude Max limits, Projects, Claude Code | `[email, passkey]`   | `setup-token` (~1yr) **recommended** | —                                                                                                                                                                |
| `cursor`  | Cursor Pro model pool                    | `[passkey, totp]`    | `api-key`                            | —                                                                                                                                                                |
| `grok`    | SuperGrok models, DeepSearch             | `[passkey, totp]`    | —                                    | —                                                                                                                                                                |
| `gemini`  | Gemini Advanced, Deep Research           | `[]`                 | —                                    | "Google requires you to approve sign-ins yourself. Agent Harbor will notify you when it needs a quick sign-in; it can't keep this account signed in unattended." |

### 1.3 The consent UX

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

- **Method is progressive disclosure.** "Keep signed in" auto-selects the most autonomous
  available method (`passkey > issued-token > totp > email`). An **Advanced ▾** expander
  lets the user override and names each plainly:
  - _Register an Agent Harbor passkey_ (recommended) — "One approval now; unattended
    forever. Revoke by removing 'Agent Harbor' from your account's passkeys."
  - _Save your authenticator (2FA) code_ — "You'll scan a new code or paste your setup key."
  - _Receive sign-in links by email_ — "A private, revocable forwarding address, sign-in
    emails only."
- **Honest unavailability.** When `keepSignedIn.available == false`, the checkbox is
  replaced by the `notice` (Google/Gemini). The account still connects; re-login escalates
  to the user via the normal `LoginRequest` surface.
- **Transparency expander** (required, because AH holds a login credential): what AH
  stores, what it will do (re-sign-in only; never changes account settings), how to revoke,
  and the autonomy badge (_Notify me_ / _Stored factors_ / _+ SMS_).

### 1.4 Contract additions

`CreateLoginRequest` (contract + rest-client) gains three optional fields (all default to
the session-only behavior, so existing callers are unaffected):

```rust
pub enum LoginPurpose { SessionOnly, PersistentAccount, MintIssuedToken } // default SessionOnly
pub enum LoginAutonomy { HumanAlways, StoredFactors, PlusSms }           // default HumanAlways
pub enum EnrollFactor  { Passkey, Totp, EmailChannel }

// added to CreateLoginRequest:
purpose: LoginPurpose,          // default session_only
autonomy: LoginAutonomy,        // default human_always
enroll: Vec<EnrollFactor>,      // default [] (empty = session only)
```

These thread through `CreateLoginRequestParams` → the durable `LoginRequestRecord` so the
completion handler knows what to enroll. `LoginAutonomy` maps 1:1 onto the existing
`ah_credentials::two_factor::AutonomyLevel`.

### 1.5 Post-login enrollment behavior

On the `completed` transition (or inline during the driven login), AH branches on
`enroll` / `purpose`, performing each enrollment in the driven provider-origin browser:

| selection                   | action                                                                                                                                                                                                                        | stored as                                           |
| --------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------- |
| `Passkey`                   | drive `navigator.credentials.create()` at the provider origin via a **CDP virtual authenticator** (`WebAuthn.addVirtualAuthenticator` + `addCredential`); user approves "add passkey"; seal `SoftTokenCredential` private key | vault (shareable)                                   |
| `Totp`                      | capture the TOTP seed when the user adds/enters an authenticator during sign-in                                                                                                                                               | `VaultTwoFactorStore`, `SecretTier::TwoFactor`      |
| `EmailChannel`              | mint an `InboundAddress`; set up scoped forwarding / mailbox read                                                                                                                                                             | `email_link.rs` channel record                      |
| `MintIssuedToken` (purpose) | run the provider's mint (`claude setup-token`)                                                                                                                                                                                | `store_shared_setup_token` → `LongLivedIssuedToken` |

After enrollment AH records the account's `CredentialKind` + autonomy so refresh
orchestration (`refresh.rs`) takes over proactive verify/re-login.

**Verification note.** Passkey and TOTP enrollment are verifiable end-to-end against the
hermetic mock RP (`ah-cred-test-server` `WebAuthnRp` / `verify_totp`). Real-provider
acceptance of a non-attested soft-passkey, and the email/SMS channels against real
providers, remain gated behind the live suite (M15); the UI only offers a method the
capability descriptor marks available.

---

## Part 2 — Credential transfer (local → platform)

### 2.1 Goal

A user logs in / enrolls hard credentials on a **local** AH instance (their workstation,
with a real browser), then **transfers** the captured material to the **Agent Harbor
platform** (a remote AH server) so the hosted fleet can use it. This is the
"log in where the browser is, run where the compute is" bridge, and the primary path for
the first user (who logs in locally, then pushes to the platform).

Builds on the existing kind-aware cross-server transfer primitives (M8c). Part 2 adds the
**local-daemon → remote-platform** direction with an explicit, auditable envelope and both
CLI and UI flows.

### 2.2 What transfers, and how each kind is handled

| `CredentialKind`                    | transferable?               | notes                                                                      |
| ----------------------------------- | --------------------------- | -------------------------------------------------------------------------- |
| `StaticKey`, `LongLivedIssuedToken` | ✓ shareable                 | the clean case — one sealed object, valid fleet-wide                       |
| `BrowserSession` (cookies)          | ⚠ only if not device-bound | DBSC-bound sessions (Google) are refused with a clear reason               |
| `TOTP seed`, soft-passkey           | ✓ shareable factors         | these are the point — they enable unattended re-login on the platform      |
| `RotatingToken` (Codex-style)       | ✗ never live                | per-executor lineage; transfer is refused — the platform must mint its own |

### 2.3 Transfer envelope

A single sealed, versioned envelope (re-encrypted under a transfer key, never plaintext on
the wire), carrying: `{schemaVersion, source, items[]}` where each item is
`{account, provider, kind, payload, factors[]}`. `payload` is the kind-specific sealed
blob; `factors` carries the enrolled hard-credential material (TOTP seed / sealed passkey
private key / email-channel descriptor). Device-bound and per-executor-lineage items are
excluded at export with a recorded reason.

### 2.4 CLI flow

```
# On the LOCAL instance — export selected accounts to a sealed bundle:
ah credentials export \
    --account "openai:alice@example.com" [--account ...] \
    [--all] \
    --out ./creds-bundle.ahc \
    [--include-session] [--include-factors]      # default: factors yes, session only if portable

# Push directly to a platform server (export + upload in one step):
ah credentials push \
    --account "openai:alice@example.com" \
    --server https://app.agentharbor.com \
    [--token <platform-api-token> | --login]     # auth to the platform
    [--dry-run]                                   # print what WOULD transfer + refusals

# On the PLATFORM (or any target) — import a bundle:
ah credentials import ./creds-bundle.ahc [--overwrite]
```

- `push` is the first-user path: it performs `export` into an in-memory envelope and uploads
  to the platform's import endpoint over TLS, authenticating with a platform token (or an
  interactive platform login).
- `--dry-run` lists each account, its resolved `CredentialKind`, and whether it will
  transfer / be refused (device-bound session, rotating-token lineage) — so nothing moves
  silently.
- Refusals are explicit and per-item; a partial push reports exactly what landed.

### 2.5 UI flow

In **Portal → Credentials**, each connected account card gains a **"Push to platform ⇡"**
action, plus a bulk **"Push accounts to platform"** button:

1. Select account(s) → **Push to platform**.
2. A sheet shows the **transfer preview**: per account, the kind, what will transfer
   (token / session / factors), and any **refusals** with the reason ("Google session is
   device-bound — the platform will ask you to sign in there").
3. Choose/confirm the **destination platform** (saved servers, or add one) and authenticate
   (reuse the platform session or paste a platform token).
4. Confirm → progress → a result summary (landed / refused per item), and the platform-side
   account now appears with its health.

The UI calls the same transfer endpoint the CLI `push` uses; the preview is the `--dry-run`
result rendered.

### 2.6 Security & audit

- Envelope is sealed end-to-end; the transfer key is never persisted in the bundle.
- Every export/push/import emits an audit event (who, which accounts, which kinds, outcome).
- The platform import is idempotent per `(account, provider, kind)`; `--overwrite` required
  to replace an existing credential.
- Device-bound and rotating-lineage credentials are **structurally** excluded — the export
  path cannot be forced to emit them.

---

## Milestone slices

- **H1** — contract fields (`purpose`/`autonomy`/`enroll`) + `GET /login-capabilities/{provider}`
  - per-provider descriptor table + rest-client methods.
- **H2** — WebUI consent step (benefit headline, grant checkboxes, Advanced method picker,
  transparency expander, Google notice path), wired into the Add-account flow.
- **H3** — post-login enrollment drivers: passkey (CDP virtual authenticator) + TOTP capture
  verified against the mock RP; email-channel + setup-token wiring.
- **H4** — credential transfer local→platform: envelope, `ah credentials export/push/import`,
  and the Portal "Push to platform" UI; dry-run preview; audit.
- **H5** (gated) — real-provider acceptance + end-to-end first-user live test (M15 suite).
