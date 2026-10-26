---
title: Credential Automation — Discovery Findings (D1–D3)
status: Draft
last_updated: 2026-09-08
---

# Credential Automation — Discovery Findings (D1–D3)

This is the Phase-0 findings artifact for
[Credential-Automation.md](Credential-Automation.md) spikes **D1** (per-agent credential
handling), **D2** (per-provider login-method configurations), and **D3** (credential-type ×
capability taxonomy). It is produced from three sources: the vendored agent source clones at
`/home/zahary/ah/analytics/third-party/` (D1a), Agent Harbor's own credential model + web research
for the closed-source agents (D1b), and provider-documentation web research (D2). Evidence is cited
inline. Uncertainties are called out; they become the acceptance targets for the gated live suite
(milestone M15).

## D1 — Per-agent credential handling

The column that matters most is **Rotation & reuse** — it decides whether a credential is a
per-executor lineage (never shared live) or a shareable static object, per the credential-kind
taxonomy in [Credential-Automation.md](Credential-Automation.md).

| Agent                                     | Credential type(s)                                                                                        | Native storage                                                                                      | Refresh                                                                | Rotation & reuse behavior                                                                                                                                                                                                                                   | Multi-executor verdict                                                                                                                                                                                  |
| ----------------------------------------- | --------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Codex / ChatGPT**                       | OAuth access+refresh+id JWT; or `OPENAI_API_KEY`                                                          | `$CODEX_HOME/auth.json` (`~/.codex/auth.json`, 0600) or OS keyring                                  | Self-refresh POST `auth.openai.com/oauth/token` on 401 + proactively   | **Rotates** (writes new refresh token if returned) + **explicit reuse-detection**: `refresh_token_reused`→exhausted, `_expired`, `_invalidated`→permanent re-login (`codex-rs/login/src/auth/manager.rs:1315-1342`)                                         | **Per-executor lineage — mandatory.** The proven multi-machine invalidation case.                                                                                                                       |
| **Claude Code**                           | Subscription OAuth (`sk-ant-oat`/`ort` + `expiresAt`); or `ANTHROPIC_API_KEY` / `CLAUDE_CODE_OAUTH_TOKEN` | Keychain `Claude Code-credentials` / `~/.claude/.credentials.json` (0600)                           | Auto-refresh; warns ≤3d pre-expiry; `apiKeyHelper` re-runs every 5 min | **Rotation/reuse: undocumented (closed source)**, but observed single-use: a refresh invalidates every other holder ([Credentials-Management.md](Credentials-Management.md#claude-code-an-independent-setup-token-never-the-interactive-oauth-credential)). | Per-executor lineage (rotating, `RefreshTokenSemantics::Rotating`); reuse detection to confirm in M15. Static key / `setup-token` is shareable.                                                         |
| **Cursor**                                | Browser OAuth/session bearer (opaque); or **`CURSOR_API_KEY`** (subscription-pool, CI-recommended)        | OS keychain, or unencrypted file when `AGENT_CLI_CREDENTIAL_STORE=file`; exact path unpublished     | Session: not documented                                                | Session rotation/reuse undocumented; **but `CURSOR_API_KEY` is a long-lived subscription-backed key** (draws the shared usage pool)                                                                                                                         | **Easy via `CURSOR_API_KEY`** — shareable long-lived credential. Opaque OAuth session (if used) = per-executor lineage.                                                                                 |
| **Gemini / Google**                       | Google OAuth access+refresh; or `GEMINI_API_KEY`                                                          | `~/.gemini/oauth_creds.json` (0600) or keychain (`HybridTokenStorage`)                              | `google-auth-library` auto-refresh on expiry                           | **No client-side rotation** — `saveCredentials` merges/preserves the existing refresh token (`gemini-cli/packages/core/src/code_assist/oauth-credential-storage.ts:69-86`); invalidation is Google-server-side                                              | Refresh token portable: Google refresh tokens do not rotate ([expiration rules](https://developers.google.com/identity/protocols/oauth2#expiration)). D2's DBSC binds browser sessions, not this token. |
| **Grok (xAI official CLI)**               | OAuth/OIDC (`auth.x.ai`) access+refresh; or `XAI_API_KEY`                                                 | `$GROK_HOME/auth.json` / `~/.grok/auth.json`                                                        | OIDC refresh grant                                                     | Not documented; installed `0.2.73` cached the OAuth bearer across retries → dynamic local switching unsafe                                                                                                                                                  | Per-executor lineage (conservative). Static key shareable.                                                                                                                                              |
| **goose**                                 | API keys (most providers); OAuth device-flow (kimicode, copilot, chatgpt_codex)                           | Keyring (`goose`) or `~/.config/goose/secrets.yaml`; OAuth JSON under `~/.config/goose/<provider>/` | Self-refresh `grant_type=refresh_token`                                | **Rotates**, but **no reuse-detection** — any refresh failure → clear + re-auth (`goose/crates/goose/src/providers/chatgpt_codex.rs:829-864`)                                                                                                               | Rotating OAuth → per-executor lineage; API keys shareable.                                                                                                                                              |
| **opencode** (vendored = older Go impl)   | Provider API keys; GitHub OAuth → ephemeral Copilot bearer                                                | **Writes nothing**; reads `gh`'s `~/.config/github-copilot/hosts.json`                              | On 401 re-exchange GitHub token → new bearer (in-memory)               | No rotation of the GitHub token (owned by `gh`); bearer ephemeral                                                                                                                                                                                           | Bearer is per-process; GitHub token managed externally.                                                                                                                                                 |
| **continue** (vendored: Hub auth stubbed) | Model-provider API keys; MCP-server OAuth                                                                 | Continue config; MCP tokens in `globalContext.mcpOauthStorage`                                      | MCP SDK handles refresh                                                | MCP token rotation via SDK; no reuse-detection in Continue's code                                                                                                                                                                                           | API keys shareable; MCP tokens per-endpoint.                                                                                                                                                            |
| **aider**                                 | Provider API keys only; OpenRouter PKCE → a long-lived **API key**                                        | env / `.env` / `~/.aider/oauth-keys.env`                                                            | None                                                                   | No refresh tokens anywhere                                                                                                                                                                                                                                  | Fully shareable (static keys).                                                                                                                                                                          |

**Cross-agent conclusions.**

- **Rotating OAuth with reuse-detection is real and load-bearing** — proven for Codex/ChatGPT in
  source, and the exact failure our per-executor-lineage design exists to prevent.
- **Rotate-but-wipe-on-failure** (goose, cline-WorkOS): less catastrophic than reuse-detection (no
  family kill), but still per-machine — a second machine's stale token fails and forces re-auth.
- **Non-rotating** (Gemini, agy) is the exception: a Google OAuth refresh token is not replaced on
  refresh and stays valid until revoked or unused for six months
  ([Google: Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)),
  so one login can serve several executors. Google's _session_ binding (D2, DBSC) applies to
  browser cookie sessions, not to OAuth tokens; it blocks migrating a Google web session, not
  syncing the token. The first sign-in still needs a headed login.
- **Static keys and long-lived issued tokens** (aider OpenRouter key, `OPENAI_API_KEY`,
  Claude `setup-token`, `CURSOR_API_KEY`, Copilot PAT, Codex Biz/Ent `CODEX_ACCESS_TOKEN`, …) are the
  freely shareable credentials. The subscription-backed long-lived-token landscape across the wider
  agent ecosystem is catalogued in [Agent-Subscription-Auth.md](Agent-Subscription-Auth.md); it
  collapses the headless story for most agents, leaving consumer Codex and Gemini/Antigravity as the
  hard cases.
- **AH already reconciles per-agent freshness** via the managed-home rules
  (`Credentials-Management.md §"AH-Managed Agent Homes and Subscription Token Refresh"`, lines
  432-499; implemented in `crates/ah-cli/src/agent/start.rs:7400-7498, 7691-7820`). M1 extends this
  home from per-`(agent,account)` to per-`(agent,account,executor)`.

## D2 — Per-provider login-method configurations

| Provider               | Login methods                                                                     | 2FA options                                                               | Device/session binding                                                                          | Automatability                                                                                                                                                                                                         |
| ---------------------- | --------------------------------------------------------------------------------- | ------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **OpenAI / ChatGPT**   | email+password; Google/MS/Apple SSO; passkey; SAML (enterprise)                   | TOTP, push (ChatGPT app), SMS/WhatsApp                                    | Risk-based new-device challenge → push, falls back to **email OTP**; no public DBSC             | password+**TOTP(seed)** → unattended; email OTP → semi (needs mailbox); push/passkey → human                                                                                                                           |
| **Anthropic / Claude** | Google/Apple SSO; **email magic-link/code** (no password); SAML+OIDC (enterprise) | none native — the email link _is_ the factor; else inherited from IdP     | email verify per new sign-in; no public DBSC                                                    | email link → semi (mailbox/forwarding); **API key → fully unattended, bypasses browser**; **`setup-token` (subscription: Pro/Max/Team/Ent) → mint via ONE interactive login, then ~1yr headless, model-requests-only** |
| **Google / Gemini**    | Google password; passkey; Workspace SAML/OIDC                                     | Google prompt/push (default), TOTP, SMS, FIDO2 key, passkey, backup codes | **DBSC GA in Chrome 2026, on by default, un-disableable in Workspace** + aggressive risk engine | **Hardest** — migration fails off-device; needs **headed human-assisted first login on the automation host**, then reuse there                                                                                         |
| **Cursor**             | email+password; Google/GitHub OAuth; magic-link; SAML/OIDC+SCIM                   | **native TOTP (recommended), SMS**; plus IdP's                            | social logins delegate to Google/GitHub; no public DBSC                                         | native password+**TOTP(seed)** → unattended; magic-link → semi; OAuth path → inherits provider                                                                                                                         |
| **xAI / Grok**         | email+password; Sign in with X; Google; Apple; enterprise SSO                     | **TOTP** + backup codes; SMS via X path                                   | X-path inherits X's aggressive new-device challenges                                            | native password+**TOTP(seed)** → unattended; X/Apple path → often human                                                                                                                                                |

**Automatability legend.** _Unattended (given a stored factor):_ email+password, TOTP(seed),
long-lived issued token. _Semi (needs a channel):_ email magic-link/OTP (mailbox read or scoped
forwarding), SMS (SMS gateway). _Human escalation:_ push approval, hardware security key,
platform/hardware passkey. _Effectively impossible headless:_ platform passkey without a
virtual-authenticator harness; anything gated by DBSC when not on the enrolled device.

## D3 — Credential-type × capability taxonomy

The synthesis that drives the automation-vs-escalation and shareable-vs-per-executor branching.
"Migrate" cross-references [Browser-Session-Migration.md](Browser-Session-Migration.md); the
browser-encryption/DBSC facts come from the prior research pass.

| Credential type                                                    | AH can store?                      | Use/satisfy unattended?                           | Refresh unattended?      | Migrate across executors?                                                          |
| ------------------------------------------------------------------ | ---------------------------------- | ------------------------------------------------- | ------------------------ | ---------------------------------------------------------------------------------- |
| **Static API key**                                                 | ✓ (registry/vault)                 | ✓                                                 | n/a (no expiry)          | ✓ **shareable** — one vault object for the fleet                                   |
| **Long-lived issued token** (Claude `setup-token`, OpenRouter key) | ✓                                  | ✓                                                 | n/a / manual re-mint     | ✓ shareable until expiry                                                           |
| **Rotating OAuth + reuse-detection** (Codex)                       | ✓                                  | ✓ while valid                                     | ✓ (agent self-refreshes) | ✗ **per-executor lineage — never share live**                                      |
| **Rotating OAuth, wipe-on-fail** (goose, cline)                    | ✓                                  | ✓                                                 | ✓                        | ✗ per-executor lineage                                                             |
| **Non-rotating OAuth** (Gemini, agy)                               | ✓                                  | ✓                                                 | ✓                        | ✓ shareable — the refresh token does not rotate (DBSC binds browser sessions only) |
| **Browser cookie session**                                         | ✓ (SessionBundle)                  | ✓                                                 | via re-login             | ⚠ only if **not** device-bound (DBSC)                                             |
| **TOTP seed**                                                      | ✓ (vault, `SecretTier::TwoFactor`) | ✓ generate code                                   | n/a                      | ✓ **shareable** — the enabler of unattended re-login on any executor               |
| **WebAuthn — soft-passkey (AH-held)**                              | ✓ (vault)                          | ✓ where provider accepts software authenticator   | n/a                      | ✓ shareable                                                                        |
| **WebAuthn — hardware/platform passkey**                           | ✗ (non-exportable)                 | ✗                                                 | n/a                      | ✗ — origin-bound; needs human/hybrid                                               |
| **Email magic-link / OTP**                                         | channel, not stored                | ✓ _iff_ scoped-forwarding/mailbox channel granted | n/a                      | channel is fleet-wide                                                              |
| **SMS OTP**                                                        | channel, not stored                | ✓ _iff_ SMS gateway wired                         | n/a                      | channel is fleet-wide                                                              |
| **Push approval**                                                  | ✗                                  | ✗ (human tap)                                     | n/a                      | ✗                                                                                  |

## Design implications (feeding the milestones)

1. **Per-executor lineage is required, not optional** (M1) — proven for Codex; prudent for every
   rotating-OAuth agent. Only static keys, long-lived tokens, TOTP seeds, and soft-passkeys are
   shareable vault objects.
2. **The email-link channel (M4) is load-bearing, not a nice-to-have** — it is the _only_ unattended
   path for Anthropic's passwordless login and the fallback for OpenAI/Cursor new-device challenges.
3. **Prefer, per provider, the reducible-to-unattended path**: password+TOTP(seed) for
   OpenAI/Cursor-native/Grok-native; a long-lived issued token for Anthropic (an **API key** skips
   the browser entirely; a **`setup-token`** needs one interactive mint, then ~1yr headless — the
   cleanest paths).
4. **Gemini/Google sign-in is escalation-first** (M6): DBSC + push default ⇒ plan a headed,
   human-assisted first login and do not attempt browser-session migration. The resulting OAuth
   login does not rotate, so it is synced like a long-lived token rather than re-acquired on every
   host.
5. **New-device/IP challenges fire on fresh profiles across the board** ⇒ stable per-executor device
   identity + session reuse (M1, M7), and expect an email/push challenge on first login per
   executor.
6. **AH's managed-home freshness machinery is the substrate** M1 extends — not a rewrite.

## D4 — escalation mechanisms (decision record)

When automation cannot proceed and a human must complete the login, AH has three surfaces
(implementation status per the repo, 2026-09-09):

| Surface                                                                                                                | Use                                                                            | Status                                                                                                |
| ---------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------- |
| **LocalDesktop** — real top-level browser window in the user's own session                                             | login escalation when **AH runs on the user's machine** (real desktop present) | contract implemented (`LoginSurfaceKind::LocalDesktop`, `LinuxLocalDesktopDetector`)                  |
| **RemoteView** — full-desktop **wayvnc → noVNC** in AH's hidden nested compositor, request-scoped `/novnc/{id}/` proxy | login escalation when **AH is remote/headless**                                | **implemented** (wayvnc + novnc_proxy providers; per-request registry)                                |
| **CDP screencast + input** — viewport-only stream into a `<canvas>`                                                    | **mid-run intervention only** (CAPTCHA, an already-loaded page)                | **planned** — capability flag + notification plumbing exist; no `Page.startScreencast` viewport built |
| RustDesk (bundled baseline remote desktop)                                                                             | future baseline for RemoteView                                                 | **stub** (state-tracking only)                                                                        |

**Decisions:**

1. **Interactive login uses a navigation-chrome surface (LocalDesktop or VNC/noVNC), never CDP
   screencast.** Login requires real chrome — pick the OAuth provider, recover from a wrong-password
   page, and verify the origin against phishing — which a viewport-only screencast (~10–30 fps, no
   address bar) cannot provide. Screencast is reserved for mid-run CAPTCHA/intervention on a loaded
   page.
2. **The surface is chosen by the _viewer's_ environment** (local vs remote), owned by the
   `LoginRequest` for exactly its lifetime (per-request registry; no global state, no timeout race).
3. **Passkey logins — prefer an AH-managed login passkey; escalate only when that's unavailable.**
   A _user's_ hardware passkey can't be used at the executor (the ceremony must run where the
   authenticator is; caBLE needs BLE proximity to the executor), so those escalate to LocalDesktop /
   user-device handoff + session import. But the far better path is an **AH-managed login passkey**
   (opt-in): AH holds a software passkey the user registered on their provider account, and the
   driven browser satisfies the provider's WebAuthn login itself via a **CDP virtual authenticator**
   at the provider's origin — fully unattended, no escalation, independent of the user's viewing
   device. Works where the provider accepts a non-attested soft-passkey (per-provider; extends D2);
   see [Credential-Automation.md](Credential-Automation.md) §"Passkeys — two very different models".
4. **Implementation gaps to close in M6**: the user-facing CDP screencast viewport (for mid-run
   intervention) and the RustDesk baseline provider; wayvnc/noVNC + the LocalDesktop path + the
   LoginRequest registry already exist and are the near-term escalation substrate.

## D5 / D6 — pointers

D5 (email one-time-link forwarding) findings live in
[Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md) §"Per-provider link survey"
(Anthropic sender anchor `mail.anthropic.com`; cross-device magic-link→code wrinkle). D6
(Codex/ChatGPT weekly-limit resets) findings live in
[Credentials-Management.md](Credentials-Management.md) §"Weekly-Limit Resets and Capacity Planning"
(banked resets, **30-day expiry**; open item: the exact headless trigger API).

## Open questions → live-suite targets (M15)

- **Claude Code and Cursor** refresh-token rotation / reuse-detection are undocumented; confirm
  empirically against the dedicated live accounts (does a second-machine use invalidate the first?).
- **Grok CLI identity** (resolved from source in M2; the installed binary is still a live
  check): AH targets xAI's official OAuth `grok` CLI (Grok Build, `xai-org/grok-build`;
  `auth.x.ai`, `$GROK_HOME/auth.json`, schema in [3rd-Party-Agents/Grok-Build.md](3rd-Party-Agents/Grok-Build.md)),
  _not_ the API-key-only community `@vibe-kit/grok-cli`. Confirm `grok --version` and
  `grok login --help` on the operator's machine in the live matrix.
- **opencode** vendored clone is the older Go implementation; re-survey against current TS opencode
  before committing an adapter.
- **Codex reset-token mechanics** remain D6 (separate spike).
- **Which providers accept an AH-managed non-attested soft-passkey** as a (ideally passwordless)
  login factor — the gating fact for the escalation-eliminating AH-managed-login-passkey model
  (extends D2). Confirm per provider whether registration is possible, whether attestation is
  enforced, and whether passkey-only sign-in is allowed.

## Related specs

[Credential-Automation.md](Credential-Automation.md) ·
[Credentials-Management.md](Credentials-Management.md) ·
[Browser-Session-Migration.md](Browser-Session-Migration.md) ·
[Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md) ·
[`Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org).
