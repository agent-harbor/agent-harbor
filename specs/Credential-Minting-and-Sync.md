---
title: Credential Minting & Sync (authenticated-browser → vault → remote server)
status: Draft
last_updated: 2026-10-15
related:
  - Credential-Automation.md
  - Hard-Credential-Enrollment-and-Transfer.md
  - Browser-Session-Migration.md
  - Email-Login-Link-Forwarding.md
  - CLI/credentials.md
---

# Credential Minting & Sync

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ4, CRED-AREQ5, CRED-AREQ6
([Credential-Automation.md § Authoritative Requirements](Credential-Automation.md#authoritative-requirements)).

## Overview

Agent Harbor turns an interactive sign-in into durable, vault-sealed credentials and synchronizes
them across the developer's executors:

1. **Mint or capture a soft credential** — a long-lived issued token
   (`CredentialKind::LongLivedIssuedToken`, such as Claude's ~1-year `setup-token`), a portable
   browser session (`CredentialKind::BrowserSession` packaged as a `Migratable` `SessionBundle`),
   or an OAuth token pair (`CredentialKind::RotatingToken`) — and **sync** it to the remote servers
   and executors that run sessions. Syncing soft credentials serves two purposes:
   - **Immediate warm start:** remote CLI coding agents and web/browser chat sessions start
     immediately with an already-authenticated token or browser profile, without paying per-session
     login latency or triggering provider anti-bot step-up challenges.
   - **Soft-credential-only posture (`LoginAutonomy::HumanAlways`):** developers who prefer never
     to hand hard credentials (TOTP seeds, passkeys, email forwarding channels) to Agent Harbor can
     authenticate manually, sync the resulting soft credential across their fleet, and re-mint when
     Agent Harbor notifies them of impending expiry.
2. **Optionally enroll and sync a hard credential** (`LoginAutonomy::StoredFactors`) — a TOTP seed,
   AH-managed soft-passkey, or least-privilege email magic-link channel — so that when a soft
   credential eventually expires, Agent Harbor can re-authenticate and mint a fresh soft credential
   unattended.

CLI command syntax and flags for `ah credentials mint`, `push`, `pull`, and `sync` are specified in
[CLI/credentials.md](CLI/credentials.md).

## Implementation Status

| Component                                                                | Status | Notes                                                                                                                                                                              |
| ------------------------------------------------------------------------ | ------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah credentials mint --provider claude\|codex\|gemini` (provider CLI)    | ✓      | [`mint.rs`](../crates/ah-cli/src/credentials/mint.rs): wraps `claude setup-token`, `codex login`, and Gemini OAuth in an isolated temp HOME; supports `--from-stdin`/`--from-file` |
| Registry ⇄ vault envelope bridge (`ah-registry-credential/v1`)           | ✓      | [`vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs), [`vault_payload.rs`](../crates/ah-credentials/src/vault_payload.rs)                                         |
| Open-server blind relay (`/api/v1/vault/objects*`) and `push` / `pull`   | ✓      | [`vault_objects.rs`](../crates/ah-rest-server/src/handlers/vault_objects.rs), [`sync.rs`](../crates/ah-cli/src/credentials/sync.rs)                                                |
| Launch projection for minted Claude `setup-token` and Gemini OAuth       | ✓      | Projects `CLAUDE_CODE_OAUTH_TOKEN` (with `ANTHROPIC_API_KEY` blanked) and `$HOME/.gemini/{oauth_creds,google_accounts,settings}.json`                                              |
| Portable `SessionBundle` vault sealing and cross-executor injection      | ⚠     | [`session.rs`](../crates/browser-credentials-migration/src/session.rs) (M7); verify-failure discard e2e pending                                                                    |
| BYO-profile (`--from-browser` / `--profile-dir`) and CDP-driven mint     | ☐      | Planned (M20 / CM3)                                                                                                                                                                |
| Daemon background sync materialization and encrypted-at-rest launch read | ☐      | Planned (AH-M14 in [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md))                                                                                                                   |
| Email-Channel inbound bridge and Gmail least-privilege forwarding filter | ☐      | Correlation engine in [`email_link.rs`](../crates/ah-credentials/src/email_link.rs) (✓); inbound webhook and Gmail API filter setup planned (M23 / CM4–CM5)                        |
| `LoginRequest` overdue `expiresAt` sweeper and resume guard              | ☐      | Planned (M24 / CM6)                                                                                                                                                                |

## Soft-Credential Minting and Capture

Serves: CRED-AREQ2, CRED-AREQ3.

### Open-Crate Browser-Automation Boundary

Browser-driving algorithms for credential acquisition and consent (CDP attach, login and token-mint
DOM sequences) reside in the **open, non-commercial modules** (`ah-credentials`, provider adapters,
and open browser-automation crates) rather than behind the `platform` submodule:

- **Provider-CLI minting (✓):** `ah credentials mint` invokes the provider's own mint/login CLI
  (`claude setup-token`, `codex login`, or Gemini "Login with Google") inside an isolated temporary
  `HOME` so the developer's personal configuration is untouched, captures the emitted credential,
  writes it to the credential registry, and seals it into the local vault when a vault is
  initialized on the device.
- **BYO-profile and AH-driven CDP minting (☐ Planned, M20):** When the developer is already signed
  in to the provider in a daily browser profile (`--from-browser` / `--profile-dir`) or an
  AH-managed browser profile, Agent Harbor attaches to Chromium via CDP (`--remote-debugging-port`)
  through the open browser `Primitive` seam, drives the OAuth consent or token-mint DOM in that
  authenticated profile without a fresh login ceremony, and captures the resulting
  `LongLivedIssuedToken` and/or portable `SessionBundle`.

### Minting Flow (`claude setup-token`)

1. Resolve the target environment (isolated temporary `HOME`, BYO browser profile, or AH-managed
   profile directory).
2. **Run the provider mint:** invoke `claude setup-token` (or read an already-minted token via
   `--from-stdin` / `--from-file`). Because the browser profile is authenticated, the developer
   approves the OAuth consent once and Agent Harbor captures the emitted `CLAUDE_CODE_OAUTH_TOKEN`
   (`sk-ant-...`) and expiry metadata.
3. **Register and seal:** write the account to the local credential registry (`accounts.toml` +
   `keys/{account}/claude.{json,enc}`) as `CredentialKind::LongLivedIssuedToken` and seal it into
   the local vault via `vault_bridge::seal_account`.
4. **Launch projection:** when `ah agent start --account` launches Claude Code with a setup-token
   account, Agent Harbor exports `CLAUDE_CODE_OAUTH_TOKEN` and explicitly blanks `ANTHROPIC_API_KEY`
   so a host environment variable cannot shadow the subscription token. For Gemini OAuth accounts,
   Agent Harbor materializes `$HOME/.gemini/{oauth_creds,google_accounts,settings}.json` in the
   managed home.

## Registry ⇄ Vault Bridge and Cross-Executor Sync

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ6.

### The Registry ⇄ Vault Envelope (`ah-registry-credential/v1`)

Two local stores hold credentials on a device:

- **The credential registry** (`accounts.toml` + `keys/{account}/{agent}.{json,enc}`), read by
  `ah credentials list` and `ah agent start --account`.
- **The zero-knowledge vault** (`vault/objects/<id>.json`), whose opaque ciphertext objects are
  replicated across devices by `ah-vault-sync-client`.

`vault_bridge` connects them using the versioned `RegistryVaultPayload` envelope
(`schema: "ah-registry-credential/v1"`), keyed deterministically by `object_id(account, agent)`:

- **Envelope contents:** account metadata (`agent`, `name`, `aliases`, `CredentialKind`, at-rest
  encryption preference, freshness timestamps) plus the canonical credential payload, sealed under
  the vault's per-object DEK. Top-level freshness metadata mirrors the inner timestamps so the
  sync conflict resolver (`ah_vault_sync_client::resolve`) can compare versions.
- **Push reconciliation (`reconcile_registry_into_vault`):** before `ah credentials push` or
  `sync --push` uploads to a server, every eligible registry entry is compared against its local
  vault object. Sealing is **content-addressed**: unchanged credentials are not re-sealed, so the
  object version and the relay's optimistic-concurrency counter advance only when credential
  material or metadata actually changes.
- **Pull materialization (`materialize_into_registry`):** after `ah credentials pull` or
  `sync --pull` downloads and verifies vault objects, personal `ah-registry-credential/v1`
  envelopes are written back into the local credential registry. A local registry entry modified
  since the last sync is preserved unless the pulled object is fresher (`last_refresh` → expiry →
  mtime).

### Sync Policy by Credential Tier

| Credential / Factor Kind                           | Tier | Default Sync Behavior                 | Rationale & Invariants                                                                                                                                                                                             |
| -------------------------------------------------- | ---- | ------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `LongLivedIssuedToken`, `StaticKey`                | Soft | **Synced by default**                 | Stateless across machines; gives every executor immediate warm CLI launch with no refresh-token rotation conflict.                                                                                                 |
| `BrowserSession` (`SessionBundle`, `Migratable`)   | Soft | **Synced by default**                 | Portable cookies + `localStorage` + `IndexedDB` + `Fingerprint` ([Browser-Session-Migration.md](Browser-Session-Migration.md)); warms target browser profiles so web/chat sessions start without a login ceremony. |
| `RotatingToken` (Codex `auth.json`, OAuth refresh) | Soft | **Opt-in (`--include-rotating`)**     | Synced when minted/added/imported on a vault-enrolled device or pushed with `--include-rotating`. Prints `rotating_credential_warning` advising single-executor active use (workstation mint → server handoff).    |
| `Totp`, `SoftTokenCredential`, `InboundAddress`    | Hard | **Synced by default (when enrolled)** | Enables any authorized executor to re-authenticate and mint a fresh soft credential unattended when the active soft credential expires.                                                                            |
| `BrowserSession` (`SessionBundle`, `DeviceBound`)  | Soft | **Structurally excluded (refused)**   | Bound to the source device's TPM (DBSC, e.g., Google/Gemini); cannot authenticate on another host and is refused with a recorded `DroppedItem`.                                                                    |

### Open-Server Blind Relay

Both the hosted platform and the open self-hosted `ah-rest-server` expose the zero-knowledge object
relay endpoints consumed by `ah-vault-sync-client`:

- `PUT /api/v1/vault/objects/{id}` — stores or replaces an owner-scoped opaque ciphertext object,
  enforcing a monotonically increasing `version` (starting at `1`) and optional `baseVersion`
  compare-and-set.
- `GET /api/v1/vault/objects/{id}` — returns `{objectId, version, ciphertext}` for the
  authenticated owner.
- `GET /api/v1/vault/objects` — lists `{objectId, version}` summaries for the authenticated owner.

The server stores and returns hex ciphertext verbatim without ever holding the unseal keys. Clients
authenticate via an `ah login` session JWT (OAuth device grant or API-key session exchange) or a
configured `[servers.<name>]` API key ([Self-Hosted-Fleet.md](Self-Hosted-Fleet.md)).

## Hard Credential: Claude Magic-Link Email Channel

Serves: CRED-AREQ4.

When a developer opts into unattended renewal (`LoginAutonomy::StoredFactors`) for an Anthropic
account, the hard credential is the **email magic-link channel** (`email_link::InboundAddress`):
when the ~1-year `setup-token` or browser session expires, Agent Harbor drives the Claude login and
consumes the magic-link or one-time code delivered to that channel
([Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md)).

### Least-Privilege Mail Ingress via Scoped Forwarding Rule

Whole-mailbox grants (IMAP credentials or `gmail.readonly`) expose all of the developer's mail and
are **not** least-privilege. The primary design is a **sender-scoped forwarding filter that only
allows login mail from the provider to leave the mailbox**.

**Gmail API constraints:**
`users.settings.forwardingAddresses.create` and `users.settings.updateAutoForwarding` are
restricted by Google to **service accounts with domain-wide delegation** in a Google Workspace
domain; a consumer OAuth client cannot call `forwardingAddresses.create`. By contrast,
`users.settings.filters.create` (OAuth scope `gmail.settings.basic`) is available to both consumer
and Workspace accounts once the destination address is a verified forwarding address on the
mailbox. Two setup flows follow:

1. **Personal (consumer) Gmail accounts — one manual address addition, automated confirmation and
   filter:**
   - Agent Harbor mints the account-scoped inbound address
     (`{slug}.login-<token>@mail.agent-harbor.com`; see
     [Communication-Channels.md](Communication-Channels.md)) and displays it. The developer adds it
     once in **Gmail → Settings → Forwarding and POP/IMAP → Add a forwarding address**. Gmail sends
     a verification message to that inbound address.
   - **Automated confirmation:** Agent Harbor receives Google's verification message on its
     inbound bridge and automatically completes confirmation. The confirmation handler accepts only
     Google's verification sender and only while setup for that inbound address is pending.
   - **Scoped filter creation:** With a one-time OAuth grant of `gmail.settings.basic` only, Agent
     Harbor calls `users.settings.filters.create` with criteria `from:mail.anthropic.com` (and
     login/verification subject matching) and action `forward` to `<inbound>`. Only Claude sign-in
     mail ever leaves the mailbox, and the developer can revoke access at any time by deleting the
     filter or forwarding address.
2. **Google Workspace domains administered by the developer — fully automated:**
   - Using a service account granted domain-wide delegation for `gmail.settings.sharing` and
     `gmail.settings.basic`, Agent Harbor calls `forwardingAddresses.create(<inbound>)` directly,
     auto-confirms via the inbound bridge, and creates the `from:mail.anthropic.com` filter with
     zero manual steps.

**Fallbacks:**

- **Manual forwarding rule (no OAuth grant):** the developer creates the `from:mail.anthropic.com
→ <inbound>` filter manually in their mail client (same least-privilege boundary).
- **Opt-in IMAP read (`ah-bot-manager` IMAP client):** offered only as an explicit, non-default
  fallback when the mail provider supports neither API-driven nor manual sender-scoped forwarding,
  with a clear warning that IMAP grants whole-mailbox read access.

## LoginRequest Expiry

Serves: CRED-AREQ5.

While the login surface reaper ([Login-Surface-Lifecycle.md](Login-Surface-Lifecycle.md)) tears
down idle browser processes, `LoginRequest` records also enforce `expiresAt`:

- A background sweeper transitions overdue `pending` requests to `expired`.
- WebUI and TUI session-refresh handlers ignore `expired` or stale requests so an old pending login
  request is never auto-resumed on page reload.

## Planned Changes

Tracked in
[`milestones/Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org)
and [`milestones/2026-10-13-Self-Hosted-Fleet.milestones.org`](../milestones/2026-10-13-Self-Hosted-Fleet.milestones.org):

- ☐ **M20 (CM3)**: AH-driven CDP consent minting in the open crates (attaching to a BYO
  `--from-browser` / `--profile-dir` or AH-managed profile) and converging `mint` onto the
  `ah-vault` XChaCha20-Poly1305 stack (M22).
- ☐ **AH-M14**: Daemon background vault-sync materialization into the local registry, reading
  encrypted-at-rest registry accounts in `ah agent start`, and deletion tombstones.
- ☐ **M23 (CM4 / CM5)**: Email-Channel inbound webhook/IMAP bridge replacing the test-double
  `InboundEmailSource`, plus Gmail auto-confirmation and `gmail.settings.basic` filter creation.
- ☐ **M24 (CM6)**: `LoginRequest` overdue `expiresAt` sweeper and WebUI resume guard.

---

## Implementation

- [`crates/ah-cli/src/credentials/mint.rs`](../crates/ah-cli/src/credentials/mint.rs):
  `ah credentials mint` for `claude` (`claude setup-token`), `codex` (`codex login`), and `gemini`
  (Google OAuth), plus `--from-stdin` and `--from-file` ingestion.
- [`crates/ah-credentials/src/vault_payload.rs`](../crates/ah-credentials/src/vault_payload.rs):
  `RegistryVaultPayload` (`ah-registry-credential/v1` envelope) and freshness metadata projection.
- [`crates/ah-cli/src/credentials/vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs):
  `seal_account`, `reconcile_registry_into_vault`, `materialize_into_registry`, and
  `rotating_credential_warning`.
- [`crates/ah-cli/src/credentials/sync.rs`](../crates/ah-cli/src/credentials/sync.rs):
  `ah credentials sync`, `push`, and `pull` over `ah-vault-sync-client`.
- [`crates/ah-rest-server/src/handlers/vault_objects.rs`](../crates/ah-rest-server/src/handlers/vault_objects.rs):
  open-server blind relay (`PUT/GET /api/v1/vault/objects/{id}`, `GET /api/v1/vault/objects`).
- [`crates/ah-credentials/src/email_link.rs`](../crates/ah-credentials/src/email_link.rs) and
  [`crates/ah-credentials/src/email_imap_source.rs`](../crates/ah-credentials/src/email_imap_source.rs):
  `InboundAddress`, nonce/sender correlation engine, single-use token consumption, and IMAP source.

## Key Integration Tests

- [`crates/ah-cli/tests/vault_sync_e2e.rs`](../crates/ah-cli/tests/vault_sync_e2e.rs): verifies
  vault object sealing, blind-relay push/pull round-tripping, and registry materialization across
  devices.
- [`crates/ah-cli/tests/credentials_commands.rs`](../crates/ah-cli/tests/credentials_commands.rs):
  verifies `ah credentials mint`, `add`, `import`, `push`, `pull`, and `rotating_credential_warning`
  opt-in behavior.
- [`crates/browser-credentials-migration/tests/session_migration.rs`](../crates/browser-credentials-migration/tests/session_migration.rs):
  verifies `SessionBundle` capture, vault sealing, cross-executor injection, and DBSC refusal.
