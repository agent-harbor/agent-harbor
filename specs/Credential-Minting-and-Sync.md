---
title: Credential Minting & Sync (authenticated-browser → vault → remote server)
status: Draft
last_updated: 2026-10-07
related:
  - Hard-Credential-Enrollment-and-Transfer.md
  - Email-Login-Link-Forwarding.md
  - Credential-Automation.md
  - Credential-Automation-Discovery.md
---

# Credential Minting & Sync

Logging in authenticates a browser profile, but that is ephemeral (cookies
expire, sessions are device-bound). To be useful, Agent Harbor must turn an
authenticated browser into durable, managed credentials: **mint** a long-lived
issued token where the provider offers one, **capture** a hard credential for
unattended re-login, **vault** them sealed, and **sync** them to the servers /
executors that will use them.

## What exists vs. net-new (grounding; see Discovery + two code audits)

- **Vault — open, local, real.** `ah-credentials` seals with AES-256-GCM +
  Argon2id (`crypto.rs`) to `$AH_HOME/credentials/…` (`0600`). **No `platform`
  dependency.** A local `ah` daemon can store + read credentials. The
  setup-token store/read plumbing (`store_shared_setup_token`,
  `read_shared_setup_token` → `LongLivedIssuedToken`, shared) is open.
- **Real mint — net-new.** The only live `LoginTransport` (`HttpLoginTransport`)
  drives the **hermetic mock**; there is no real Anthropic setup-token mint in
  repo. Real against Anthropic today is only OAuth **refresh** of an existing
  credential (`claude.rs`).
- **Browser-driving engine — in the `platform` submodule.** The Playwright
  persistent-context automation (`launchPersistentContext(userDataDir)`) lives in
  `platform`; open crates ship a `BrowserEngineDirective` to it over
  `ElectronRpcClient` JSON-RPC-over-stdio (CDP is used only internally,
  Playwright↔Electron). The credential browser `Primitive` seam is a **stub**
  (`PrimitiveError::NotAvailable("ah browser runtime not yet wired (AH-Browser
M1–M3)")`). `ah desktop login-session` _launches_ a real Chromium and _polls_
  for completion — it does not attach/drive via CDP.
- **Local→remote transfer — net-new on `agents`.** M8c (`ah credentials
transfer`, `ah-vault/transfer.rs`, `session_bundle.rs`) is absent. The open
  `ah-vault-sync-client` exists but targets a platform-hosted blind relay.
- **Email ingress — correlation engine open, mail ingress net-new.**
  `email_link.rs` has the full nonce/allowlist/timing/single-use engine, but its
  only `InboundEmailSource` is a test double. `ah-bot-manager` has a **real**
  IMAP-read + SMTP-send + DKIM/SPF/DMARC stack (not wired to `email_link`).
  **No Gmail/Google OAuth exists.**

**Design consequence / direction:** the browser-driving algorithms (CDP attach,
login/mint DOM sequences) belong in the **open, non-commercial modules we
maintain for interfacing with the LLM services** (the provider adapters +
`ah-credentials` + a shared open browser-automation module), not locked behind
the `platform` submodule. The near-term pragmatic mint leverages the provider's
own mint CLI (`claude setup-token`) — that CLI brings its own browser/OAuth
handling, so AH only wraps it (capture → vault → sync). In parallel, the
AH-driven CDP browser-automation (the `Primitive` seam) is implemented in the
open crates so AH owns the algorithm end-to-end rather than delegating to the
platform Playwright engine.

## The command: `ah credentials mint`

Mint a long-lived credential through an authenticated browser and vault it.

### Modes

1. **BYO-profile (local, recommended).** Run on the user's own machine against
   their already-authenticated browser profile:
   ```
   ah credentials mint --provider claude \
       [--from-browser chrome|chromium|brave|edge | --profile-dir <dir>] \
       [--server https://hms.example:3001]      # also sync after minting
   ```
   The user is already signed into Claude in their daily browser; AH never drives
   a fresh login. Minting happens in that real browser; AH captures + vaults +
   (optionally) syncs. This is the cleanest path and needs no AH browser engine.
2. **Managed-profile (server-side).** Mint through the AH-managed profile a
   login-session authenticated (the current remote flow). For headless hosts this
   needs the AH-Browser runtime / platform Playwright engine to drive the consent.

### Flow (Claude setup-token, BYO-local)

1. Resolve the target profile (BYO dir, or the managed `resolve_profile_dir`).
2. **Run the provider mint**: invoke `claude setup-token`. It opens an OAuth
   consent URL in a browser; because the profile is already authenticated, the
   user approves once (or it auto-approves). Capture the emitted
   `CLAUDE_CODE_OAUTH_TOKEN` (+ expiry).
3. **Vault** it sealed as a shared `LongLivedIssuedToken`
   (`store_shared_setup_token`), keyed `(provider, account)`.
4. **Sync** (if `--server` / a configured remote): push the sealed credential to
   the remote AH server (see below).

### AH-driven CDP variant (later)

Launch Chromium with `--remote-debugging-port` on the user-data-dir, attach via
CDP, drive the mint/consent DOM, read the result. Today the DOM-driving engine is
platform's Playwright; a direct CDP client in the open crates (or wiring the
AH-Browser `Primitive`) is net-new.

## Local → remote sync

`ah credentials push --server <url> --account <provider>:<id>` (and a `--sync` on
`mint`):

- Seal the credential into a transfer envelope (re-encrypted under a transfer
  key; never plaintext on the wire), upload to the remote AH server's vault.
- Authenticate to the remote via the existing **RFC 8628 device-grant** `ah
login` (already implemented). "Logged in to a remote server" ⇒ `push` targets
  it directly.
- **Syncable** kinds: `LongLivedIssuedToken`, `StaticKey`, `TOTP seed`,
  AH-managed soft-passkey, email-channel descriptor. **Excluded** (structurally):
  `RotatingToken` lineage and device-bound `BrowserSession` (DBSC) — the remote
  mints/logs in its own.
- Transport: extend `ah-vault-sync-client` (open) to a self-hosted AH server, or
  a new `POST /api/v1/credentials/import` endpoint behind device-grant auth.

### Implementation status: registry ⇄ vault bridge (G7/G8)

What ships today (`crates/ah-cli/src/credentials/{mint,vault_bridge,sync}.rs`,
`crates/ah-credentials/src/vault_payload.rs`):

- `ah credentials mint --provider claude|codex|gemini` stores the credential as
  a **registry account** (`accounts.toml` + `keys/{account}/{agent}.json`, or
  `.enc` with `--encrypted`), so `ah credentials list` and `ah agent start
--account` see it, and seals it into the local vault when one exists. Codex and
  Gemini run the provider's own login (`codex login`, Gemini "Login with Google")
  in an isolated temporary HOME; `--from-stdin` / `--from-file` take an
  already-minted credential. `--browser-cmd` is passed to the login as `$BROWSER`.
- The sealed plaintext is a versioned envelope (`ah-registry-credential/v1`)
  carrying the account metadata (agent, name, aliases, credential kind, at-rest
  encryption preference) plus the **decrypted** canonical credential, keyed by
  the existing `object_id(account, agent)`. Freshness fields are mirrored at the
  top level so the sync conflict resolver keeps working.
- `ah credentials push` first reconciles the registry into the vault
  (content-addressed: unchanged entries are not re-sealed); `ah credentials pull`
  materializes pulled envelopes back into the registry, keeping a local entry
  that changed since the last sync unless the pulled copy is fresher.
- **Divergence from "RotatingToken excluded":** rotating OAuth logins (Codex
  ChatGPT `auth.json`, Gemini/Claude OAuth with a refresh token) are synced only
  on explicit opt-in — minting/adding/importing them on a device with a vault, or
  `push --include-rotating` — and every such sync prints a refresh-token
  reuse warning. The Claude setup-token remains the recommended fleet credential.
- Launch: a setup-token account is projected as `CLAUDE_CODE_OAUTH_TOKEN` (with
  `ANTHROPIC_API_KEY` blanked); a Gemini OAuth account is written back to
  `$HOME/.gemini/{oauth_creds,google_accounts,settings}.json` in the managed home.
- Not yet: encrypted-at-rest accounts are not readable by `ah agent start`; the
  daemon's background interval sync does not materialize into the registry; the
  transfer envelope and `--server` on `mint` are still future work.

## Hard credential: Claude magic-link email channel (unattended re-login)

The setup-token (~1yr) and cookies eventually expire; the **hard credential** for
Claude is the **email magic-link channel** so AH can re-login unattended. On
enroll, AH mints an inbound address (`email_link::InboundAddress`); on expiry it
re-runs the Claude login and consumes the magic-link/code.

### Mail ingress — automated forwarding rule is the least-privilege path

**Privilege matters more than friction here.** IMAP/`gmail.readonly` are
**whole-mailbox** grants — neither can be scoped to a single sender, so AH would
be able to read _all_ the user's mail. That is **not** least-privilege and is
rejected as the primary path. The least-privilege design is a **forwarding rule
that only lets the Claude login mail leave the mailbox** — AH never sees anything
else.

**API restriction (verified 2026-10-15 against the Gmail API reference).**
`users.settings.forwardingAddresses.create` and `users.settings.updateAutoForwarding`
are documented as "only available to service account clients that have been
delegated domain-wide authority" — i.e. a Google Workspace domain admin's
service account. An ordinary OAuth app on a **personal (consumer) Gmail
account cannot add a forwarding address**. `users.settings.filters.create`
(scope `gmail.settings.basic`) has no such restriction, and a filter's
`forward` action targets an address that must already be a verified forwarding
address of the account. Two paths follow from this.

**Primary for personal accounts: one manual step, then automated.**
Because **AH owns the inbound address** (`{slug}.login-<token>@mail.agent-harbor.com` on the hosted platform; see [Communication-Channels.md](Communication-Channels.md) "Inbound email: agent mailboxes")
and its mailserver, everything except adding the address is automatable:

1. AH mints the inbound address and shows it; the **user adds it once** in Gmail
   (Settings → Forwarding and POP/IMAP → "Add a forwarding address"). Gmail
   sends a verification mail **to that inbound address**.
2. **AH receives the verification mail on its own Email-Channel inbound and
   auto-confirms** it (follows the confirmation link / submits the code) — no
   further human step, because AH controls the target. The confirmation-mail
   handler only accepts Google's verification sender and only while a setup for
   that address is pending.
3. User OAuth-grants `gmail.settings.basic` only; AH calls
   `users.settings.filters.create` with criteria `from:mail.anthropic.com`
   (login/verify shape) and action _forward to `<inbound>`_ — so **only** Claude
   login mail is ever forwarded. Revocable (delete the filter/forwarding address)
   and rotatable (rotate the inbound token; the user re-adds the new address).

**Fully automated for Google Workspace domains the user administers.** With a
service account granted domain-wide delegation for `gmail.settings.sharing` +
`gmail.settings.basic`, AH calls `forwardingAddresses.create(<inbound>)`
itself, auto-confirms as in step 2, then creates the filter as in step 3 — no
manual step.

Net result in both cases: a least-privilege channel — AH reads exactly the
Claude magic-links and nothing else.

**Fallbacks:**

- **Manual forwarding rule** (no API grant): the user creates the same
  `from:mail.anthropic.com → <inbound>` filter themselves (today's
  `Email-Login-Link-Forwarding.md` design). Same privilege, more user steps.
- **IMAP read** — only where a provider has no settings API and the user accepts
  it. Explicitly **not least-privilege** (full-mailbox read; cannot be scoped to a
  sender). Uses the existing `ah-bot-manager` IMAP client; offered as a
  last-resort opt-in, never the default.

### Gmail — what's net-new

No Gmail/Google OAuth exists in the repo. Personal accounts need a Google OAuth
app with `gmail.settings.basic` only (filter creation; publishing the app for
other users needs Google app verification, a test-mode app works for its test
users); Workspace domains additionally need a domain-wide-delegated service
account with `gmail.settings.sharing` for `forwardingAddresses.create`. The auto-confirm step depends on AH
owning the inbound domain + mailserver (the Email-Channel inbound bridge, which is
itself net-new — see `Email-Login-Link-Forwarding.md`). The confirmation-mail
handler reuses the `email_link` correlation engine (nonce/allowlist/single-use).

## Also: request expiry (close the stale-pending-request gap)

The surface lifecycle reaps idle _surfaces_ but a `LoginRequest` can stay
`pending` indefinitely (a day-old pending request got auto-resumed). Enforce
`expiresAt` (a sweeper transitions overdue `pending` → `expired`), and have
resume-on-refresh ignore stale/expired requests.

## Milestones

- **CM1** — `ah credentials mint --provider claude` (BYO-profile, local):
  orchestrate `claude setup-token` → capture → vault as `LongLivedIssuedToken`.
  The "login finally produces something usable" slice.
- **CM2** — `ah credentials push --server <url>` + `mint --server` sync
  (device-grant auth; transfer envelope).
- **CM3** — managed-profile / AH-driven CDP mint (needs AH-Browser runtime or
  platform Playwright).
- **CM4** — Email-Channel inbound bridge: AH-owned inbound domain/mailserver that
  receives forwarded mail + the verification mail, feeding the `email_link`
  correlation engine (replaces the test-double `InboundEmailSource`).
- **CM5** — least-privilege forwarding rule (Gmail first). Personal accounts:
  user adds the inbound as a forwarding address once → AH auto-confirms via the
  CM4 inbound → OAuth `gmail.settings.basic` → `filters.create
(from:mail.anthropic.com → <inbound>)`. Workspace domains: a domain-wide
  delegated service account also calls `forwardingAddresses.create` (the only
  way that API may be called). Manual-rule and (opt-in) IMAP-read as fallbacks.
- **CM6** — `LoginRequest` expiry sweeper + resume guard (stale-pending fix).
