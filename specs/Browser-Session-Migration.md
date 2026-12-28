---
title: Browser Session Capture, Personal-Browser Import & Cross-Executor Migration
status: Draft
last_updated: 2026-10-15
related:
  - Credential-Automation.md
  - Credential-Minting-and-Sync.md
  - Hard-Credential-Enrollment-and-Transfer.md
  - Agent-Browsers/Agent-Browser-Profiles.md
  - Browser-Automation/Browser-Command.md
---

# Browser Session Capture, Personal-Browser Import & Cross-Executor Migration

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ6, CRED-AREQ9
([Credential-Automation.md § Authoritative Requirements](Credential-Automation.md#authoritative-requirements)).

## Overview

Many provider credentials and user onboarding starting points live in **authenticated browser
sessions** — cookies, `localStorage`, and `IndexedDB` established in a user's personal browser
profiles (such as multiple Google Chrome profiles used to manage separate Claude Code and Codex
subscriptions) or in Agent Harbor's own managed browser profiles. Raw on-disk browser profile
directories are per-user and per-machine ([Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md))
because their cookie databases are encrypted with OS-bound keys (macOS Keychain, Linux Secret
Service, Windows DPAPI / App-Bound Encryption).

This specification defines how Agent Harbor:

1. **Discovers and identifies all personal browser profiles** on the user's workstation, resolving
   human-readable profile names, signed-in emails, active LLM provider sessions (`claude.ai`,
   `chatgpt.com`, `cursor.com`, `gemini.google.com`, `grok.com`), and co-located web-mail sessions.
2. **Captures and decrypts browser sessions on the source machine** into a portable, cleartext
   `SessionBundle`, maps each source profile to its own Agent Harbor account and managed browser
   profile (never clobbering multiple accounts into a single `default` profile), and seals the
   `SessionBundle` into the zero-knowledge vault (`SecretTier::BrowserSession`).
3. **Synchronizes and re-injects `Migratable` `SessionBundle`s across executors** so web/chat
   automations and profile-driven token minting start warm without repeating login ceremonies — while
   detecting and refusing `DeviceBound` (DBSC) sessions that cannot port across hardware.

## Implementation Status

| Component                                                                         | Status | Notes                                                                                                                                                                                           |
| --------------------------------------------------------------------------------- | ------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `SessionBundle` schema, AES-256-GCM sealing, and `DeviceBoundPolicy` (DBSC gate)  | ✓      | [`crates/browser-credentials-migration/src/session.rs`](../crates/browser-credentials-migration/src/session.rs)                                                                                 |
| Cross-browser SQLite cookie reader/writer (`Chromium`, `Firefox`)                 | ✓      | [`crates/browser-credentials-migration/src/lib.rs`](../crates/browser-credentials-migration/src/lib.rs)                                                                                         |
| Linux & macOS browser installation and OSCrypt survey (`ah-browser-detect`)       | ✓      | [`crates/ah-browser-detect/src/lib.rs`](../crates/ah-browser-detect/src/lib.rs), [`import.rs`](../crates/ah-cli/src/login_acquisition/import.rs)                                                |
| Collector A: Playwright `storageState` → `SessionBundle` and target injection     | ⚠     | [`session.rs`](../crates/browser-credentials-migration/src/session.rs); verify-failure discard e2e pending                                                                                      |
| Rich Chromium `Local State` / `Preferences` profile-identity & web-mail discovery | ☐      | Planned (M20): resolve human profile names, emails, and co-located web-mail sessions alongside `Default` / `Profile N` paths                                                                    |
| Collector B → Vault session pipeline with 1:1 account/profile mapping             | ✓      | M20 / M21: batch decrypt personal profiles into distinct AH accounts + vault-sealed managed-profile session objects (synced by `push`/`pull`) instead of overwriting a single `default` profile |

## Decryption at the Source Boundary

Serves: CRED-AREQ2, CRED-AREQ3.

On-disk cookie encryption (Chrome App-Bound Encryption, macOS Keychain, Linux keyring) blocks raw
file copying between machines, because the target machine does not possess the source machine's OS
keystore key. However, Agent Harbor runs on the **source machine** where the browser profile and its
OS keys reside:

- **Direct OS-keystore decryption (same-machine fast path):** All Chromium profiles within a single
  browser installation (`Default`, `Profile 1`, `Profile 2`, …) share the **same** OS keystore item
  (for example, `"Chrome Safe Storage"` in the macOS Keychain or the browser's Secret Service entry
  on Linux). Fetching that master key once per browser installation lets Agent Harbor decrypt cookie
  values across all selected profiles in memory with at most a single OS keychain prompt.
- **CDP `Network.getAllCookies` / `Storage.getCookies`:** Requests sent to a running browser process
  return decrypted `httpOnly` cookie values directly from the browser's in-memory cookie monster,
  bypassing on-disk encryption schemes (including Windows App-Bound Encryption).
- **Playwright `context.storageState({ indexedDB: true })`:** Produces a portable JSON snapshot of
  decrypted cookies, `localStorage`, and `IndexedDB` state.

**Core rule:** Never copy OS-encrypted cookie blobs into the vault or across machines. Always
**decrypt or dump to cleartext on the source machine, seal the cleartext `SessionBundle` inside the
vault envelope, sync through the vault, and inject into the target executor's profile.**

## Portability Ceilings

Serves: CRED-AREQ2, CRED-AREQ8.

1. **Device-Bound Session Credentials (DBSC) and hardware-bound tokens:** Where a provider binds a
   session to a TPM-held private key (Google/Workspace accounts with DBSC, Microsoft Entra token
   protection), the server refreshes short-lived cookies only on cryptographic proof of possession.
   A copied cookie is useless on another device by design. `detect_migratability` marks such
   sessions `Migratability::DeviceBound`, `plan_migration` refuses cross-executor transfer, and the
   target executor falls back to local re-authentication or executor routing.
2. **Device-fingerprint and IP anti-fraud checks:** Even when cookies are portable, arriving with a
   mismatched User-Agent, viewport, locale, or timezone can trigger step-up challenges. Every
   `SessionBundle` therefore carries the source profile's stable `Fingerprint`
   ([Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md) schema v2) and applies it
   when seeding the target profile.

Both ceilings are surfaced explicitly via `migratability` and `dropped` records on the bundle —
never silently ignored.

## The `SessionBundle` Artifact

Serves: CRED-AREQ2, CRED-AREQ6.

`SessionBundle` ([`session.rs`](../crates/browser-credentials-migration/src/session.rs)) is the
provider-agnostic, versioned, portable browser-session payload:

```text
SessionBundle {
  version:       u8,                  // SESSION_BUNDLE_VERSION (1)
  origins:       Vec<String>,         // scheme+host origins scoped into the bundle
  cookies:       Vec<SessionCookie>,  // cleartext name/value/domain/path/expires/secure/httpOnly/sameSite, plus the identity below
  local_storage: BTreeMap<String, Vec<(String, String)>>,
  indexed_db:    Option<Value>,       // optional Playwright IndexedDB snapshot
  fingerprint:   Fingerprint,         // UA, viewport, timezone, locale, platform
  migratability: Migratability,       // Migratable | DeviceBound | Unknown
  provenance:    Provenance,          // captured_on_executor, captured_at, verify_status
  expiry_hint:   Option<DateTime<Utc>>,
  dropped:       Vec<DroppedItem>,    // explicit audit of any non-portable origin/cookie/store
}
```

A cookie's identity is the one the source store keys it by, and the bundle keeps all of it: besides
host, name and path, its partition (Chromium's `top_frame_site_key` and `has_cross_site_ancestor`;
absent for an unpartitioned cookie) and the source scheme and port the store recorded. Writing a
cookie never widens it: an injector replaces only the row with the cookie's full identity
([Agent-Browser-Profiles.md § write cookie rows the way Chromium does](Agent-Browsers/Agent-Browser-Profiles.md)),
and a partitioned cookie the target store cannot represent is recorded in `dropped`, never written
unpartitioned.

When sealed into the vault, the session travels inside the managed Agent Browser Profile's
`acct/<account>/browser-profile` object (`ah-browser-profile-session/v1`: the profile metadata plus
the bundle's session state, its cookies and the `localStorage` and `IndexedDB` state it captured),
encrypted under the object's per-secret DEK and synced by `ah-vault-sync-client`. There is **no**
second `acct/<account>/<provider>:browser-session` object per pair. Before the object is sealed on
`push` and before it is materialized on `pull`, the cookie jar is classified with
`detect_migratability`. Only a `Migratable` jar is synced: a `DeviceBound` or `Unknown` jar is
refused on `push` and on `pull`, with its `DroppedItem`s recorded (see [Credential-Minting-and-Sync.md § Sync Policy by Credential Tier](Credential-Minting-and-Sync.md#sync-policy-by-credential-tier)).
When shared with a team, the session is signed by the designated authorized refresher.

## Multi-Profile Personal Browser Discovery

Serves: CRED-AREQ9.

Power users commonly isolate multiple subscriptions for the same provider (for example, several
Claude Pro/Max or ChatGPT Plus/Pro accounts) across separate personal browser profiles (`Default`,
`Profile 1`, `Profile 2`, … in Google Chrome, Brave, or Edge, or named profiles in Firefox).

The scan (✓, M20) is specified precisely — browser locations, session-cookie signatures, the files it
never opens, and its output — in
[Credential-Minting-and-Sync.md § Browser Scan](Credential-Minting-and-Sync.md#browser-scan-ah-credentials-scan---browsers).
It reads cookie names, hosts and expiries only; decrypting values is left to the collectors below.

When surveying installed browsers (`ah credentials scan --browsers`, `ah browser-profiles discover`,
or the onboarding wizard), Agent Harbor resolves rich identity and session metadata for every
profile:

1. **Human-readable profile identity:**
   - **Chromium family:** Reads `<user-data-dir>/Local State` (`profile.info_cache.<profile_dir>`)
     and `<profile_dir>/Preferences` (`profile.name`, `account_info`) to extract the user's chosen
     profile display name (e.g., `"Work — Claude #2"`), avatar/gaia email (e.g.,
     `alice+claude2@example.test`), and directory name (`Profile 2`).
   - **Firefox:** Reads `profiles.ini` (`Name`, `Path`, `Default`) to pair the profile slug with its
     directory.
2. **Active AI provider session detection:**
   - Checks each profile's cookie store for unexpired session cookies matching known provider domain
     groups (`claude.ai` / `platform.claude.com`, `chatgpt.com` / `auth.openai.com`, `cursor.com`,
     `gemini.google.com` / `accounts.google.com`, `grok.com` / `x.com`) and classifies each
     detected session's migratability (`Migratable` vs. `DeviceBound`).
3. **Co-located web-mail session detection:**
   - Checks the same profile for active web-mail sessions (`mail.google.com`,
     `outlook.office.com` / `outlook.live.com`, `app.fastmail.com`, `mail.proton.me`,
     `mail.yahoo.com`, `mail.zoho.com`, `icloud.com`). Detecting which email provider is already
     logged in inside that browser profile enables automated magic-link forwarding setup for that
     account ([Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md)).

## Collectors (Source Profile → `SessionBundle`)

Serves: CRED-AREQ2, CRED-AREQ9.

### Collector A — AH-Managed Agent Browser Profiles

AH-managed profiles run Chromium under Electron/Playwright. Collector A captures
`context.storageState({ indexedDB: true })`, merges the profile's v2 `Fingerprint`, runs
`detect_migratability`, and seals the resulting `SessionBundle` into the vault. The refresh
orchestrator uses Collector A after every successful login or refresh so other executors receive the
updated warm session.

### Collector B — Personal Browser Profiles (Single or Batch Import)

Collector B imports sessions from one or many personal browser profiles into Agent Harbor:

1. **1:1 Account and Profile Mapping (No `default`-Profile Clobbering):**
   - When importing multiple personal browser profiles (or when a single profile is imported for a
     named account), Agent Harbor never overwrites a single shared `default` profile with colliding
     cookies for the same domain.
   - Instead, each imported `(source_browser_profile, provider)` pair is mapped to: - A distinct **Credential Registry account** in `accounts.toml` (default slug derived from the
     provider and sanitized profile display name or email, e.g., `claude-work-2`, overridable by
     the user). - A dedicated **AH Agent Browser Profile** (`<AGENT_BROWSER_PROFILES_DIR>/<account-slug>/`)
     whose `metadata.json` (schema v2) records `loginExpectations`, `authenticatedOrigins`,
     `fingerprint`, and a `sourceBrowserProfile` provenance block (`browserId`, `profileDir`,
     `displayName`). Recording `sourceBrowserProfile` allows subsequent `ah credentials import
--from-browser --refresh` runs to re-sync updated soft credentials from the user's personal
     browser profiles without re-prompting for profile mappings. - A **vault-sealed session**: the managed profile's `acct/<account-slug>/browser-profile` object carrying the decrypted session cookies, which is the only sealed form (M21 settled that no separate `<provider>:browser-session` object is produced; see Path B1 below).
2. **Extraction Techniques:**
   - **Path B1 — Batch OS-Keystore Decrypt + LevelDB Read (Default Fast Path):**
     - Resolves the browser installation's OS encryption key once (e.g., one Keychain lookup for
       Chrome on macOS) and reuses it across all selected profiles (`Default`, `Profile 1`, …).
       _As implemented (M20):_ the key is cached for the process, so a run resolves it at most
       once (reported as `keystoreUnlocks`; tested for two profiles of one installation); `AH_CHROME_SAFE_STORAGE_PASSWORD`, when set, is the only key
       source and the OS keychain is not consulted. The sealed object is the managed profile's
       `acct/<account>/browser-profile` (decrypted cookies; no `localStorage`), not a
       separate `<provider>:browser-session` `SessionBundle` object (M21 settled on the profile object).
     - Reads SQLite `Cookies` (`Network/Cookies` or `Cookies`) from a read-only snapshot so import
       succeeds even while the user's personal browser is open and holding a WAL lock.
     - Decrypts matching provider cookies to cleartext, reads matching origin `localStorage` entries
       from `<profile_dir>/Local Storage` LevelDB, synthesizes the `Fingerprint` from the browser's
       version and OS, and constructs the `SessionBundle` while also writing the cookies into the
       account's local AH browser profile.
   - **Path B2 — Copy-on-Write CDP / Playwright Dump (Full-State Fallback):**
     - Used when a provider requires `IndexedDB` state or when Windows App-Bound Encryption (`v20`)
       prevents direct SQLite decryption.
     - Clones the profile's storage essentials into a temporary `--user-data-dir` (required on
       Chrome 136+, which refuses `--remote-debugging-port` on the default user-data directory),
       launches headless stock Chrome with CDP enabled, and extracts cleartext state via
       `Storage.getCookies` / `context.storageState({ indexedDB: true })`.

### Per-Browser Support Matrix

| Family                                         | Direct Store Decrypt (Path B1)                       | Drive + Dump via CDP/Playwright (Path B2) | Multi-Profile Metadata Source                  |
| ---------------------------------------------- | ---------------------------------------------------- | ----------------------------------------- | ---------------------------------------------- |
| Chromium (Chrome, Edge, Brave, Opera, Vivaldi) | ✓ (macOS Keychain, Linux v10/v11, Win DPAPI/COM v20) | ✓ (via throwaway `--user-data-dir` copy)  | `Local State` (`info_cache`) + `Preferences`   |
| Firefox / LibreWolf                            | ✓ (`cookies.sqlite` plaintext)                       | ✓ (via Playwright Firefox)                | `profiles.ini` (`Name`, `Path`)                |
| Safari (macOS)                                 | ✓ (`Cookies.binarycookies`, requires Full Disk)      | ✗ (no CDP; import-only)                   | Single user store (`~/Library/Containers/...`) |

## Injector (`SessionBundle` → Target Executor Profile)

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ7.

When an executor pulls a `Migratable` `SessionBundle` from the vault (via `ah credentials pull` or
daemon background sync):

1. It creates or updates the corresponding AH Agent Browser Profile
   (`<AGENT_BROWSER_PROFILES_DIR>/<account-slug>/`), writing `metadata.json` with the bundle's
   `Fingerprint` and `authenticatedOrigins`.
2. It seeds the profile's Chromium cookie store (`browsers/chromium/Cookies` in `--password-store=basic`
   plaintext/v10 mode) and the `localStorage` / `IndexedDB` state the object carries. The session
   state the profile held before is kept beside it until the migrated session is verified.
3. On first session use, explicit `ah credentials verify --method web`, or interactive / CI
   verification via `ah ask --service <chatgpt|claude|gemini|grok> --browser-profile <account-slug>`,
   it runs the provider adapter's `verifyLogin` (and, for `ah ask`, executes a real prompt in the
   already-authenticated web session without a login ceremony). If the provider rejects the migrated
   session, `VerifyStatus::Failed` is recorded and the injected session is discarded. The profile's
   previous session state is restored; when that state does not verify either, the account
   transitions to re-authentication (unattended if hard credentials are enrolled under
   `StoredFactors`, or raising a `LoginRequest` under `HumanAlways`).

## Security

Serves: CRED-AREQ6, CRED-AREQ8.

- **Never persist unencrypted bundles:** `SessionBundle` contains cleartext bearer cookies and
  `localStorage` tokens. Outside a live browser profile directory (`0700` / `0600` owner-only), it
  is only ever serialized inside the vault's authenticated encryption envelope.
- **Explicit consent and provenance:** Importing from personal browser profiles displays the
  discovered profile names, emails, and matched services so the user explicitly chooses which
  profiles enter the vault. The login fast path imports a session by itself only when the choice
  is clear; when several candidates fit, the person picks (☐ planned,
  [Login Acquisition Workflow](Agent-Browsers/Agent-Browser-Profiles.md#login-acquisition-workflow)). When shared with a team, the `SessionBundle` carries the designated
  refresher's Ed25519 signature.
- **No silent truncation:** Any origin or cookie skipped because of `DeviceBoundPolicy`, expiry, or
  unreadable encryption is recorded in `SessionBundle.dropped` and surfaced in CLI/UI reports.

## Planned Changes

Tracked in
[`milestones/Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org):

- ◐ **M20**: 1:1 account + AH browser profile creation and single-prompt batch OS-keystore
  decryption are implemented; the session cookies are sealed as the managed profile's
  `browser-profile` vault object (not a separate `<provider>:browser-session` `SessionBundle` object; M21 settled on the profile object).
  Profile-driven batch token minting is implemented for `claude` through the CDP consent driver on
  the managed profile (not `claude setup-token` in a PTY via `ah browser`); `codex login` is
  planned.
- ◐ **M21**: `ah credentials push` and `pull` sync the managed-profile session object alongside CLI tokens
  (hermetic round trip incl. an `import --from-browser` session into the target registry and Agent
  Browser Profile, and structural refusal of `DeviceBound` jars on both push and pull, are tested);
  still open: verification end-to-end with `ah ask` locally and on a self-hosted OSS server
  (operator step).

---

## Implementation

- [`crates/browser-credentials-migration/src/session.rs`](../crates/browser-credentials-migration/src/session.rs):
  `SessionBundle`, `SessionCookie`, `Fingerprint`, `Migratability`, `DeviceBoundPolicy`,
  `from_playwright_storage_state`, `to_playwright_storage_state`, `plan_migration`, `seal`, and
  `unseal`.
- [`crates/browser-credentials-migration/src/chromium.rs`](../crates/browser-credentials-migration/src/chromium.rs)
  and [`crates/browser-credentials-migration/src/firefox.rs`](../crates/browser-credentials-migration/src/firefox.rs):
  Chromium and Firefox installation/profile discovery and SQLite cookie reading/writing.
- [`crates/browser-credentials-migration/src/scan.rs`](../crates/browser-credentials-migration/src/scan.rs):
  the read-only multi-profile scan behind `ah credentials scan --browsers` (identity resolution,
  session-cookie signatures, migratability per detected session).
- [`crates/ah-browser-detect/src/lib.rs`](../crates/ah-browser-detect/src/lib.rs):
  per-OS browser installation survey, OSCrypt classification, and import-blocker detection.
- [`crates/ah-cli/src/login_acquisition/import.rs`](../crates/ah-cli/src/login_acquisition/import.rs):
  `SessionImporter` and `RookieCookieBackend` for Linux/macOS cookie decryption and validation.
- [`crates/ah-cli/src/browser_profiles/commands.rs`](../crates/ah-cli/src/browser_profiles/commands.rs):
  `ah browser-profiles discover`, `import-cookies`, and `copy-cookies`.

## Key Integration Tests

- [`crates/browser-credentials-migration/tests/session_migration.rs`](../crates/browser-credentials-migration/tests/session_migration.rs):
  verifies `SessionBundle` capture from Playwright `storageState`, vault envelope seal/unseal,
  target profile injection, verify-failure discard, and DBSC refusal for Google/Microsoft origins.
- [`crates/browser-credentials-migration/tests/e2e_live_fullstack_m15.rs`](../crates/browser-credentials-migration/tests/e2e_live_fullstack_m15.rs):
  Tier-2a/2b gated live tests (`e2e_live_session_migration_non_device_bound` and
  `e2e_live_cached_soft_credentials_propagate_and_serve_ah_ask`) verifying that cached
  `SessionBundle`s and CLI tokens propagate across hosts via the vault relay and serve authenticated
  `ah ask` queries without requiring hard credentials on the target executor.
- [`crates/browser-credentials-migration/src/chromium.rs`](../crates/browser-credentials-migration/src/chromium.rs):
  unit tests for Chromium cookie domain filtering, `v10` decryption, and `0600` permission
  hardening.
