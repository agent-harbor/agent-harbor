---
title: Browser Session Capture & Cross-Executor Migration
status: Draft
last_updated: 2026-09-08
---

# Browser Session Capture & Cross-Executor Migration

## Summary

Many agent credentials are not portable tokens but **live browser sessions** — cookies,
`localStorage`, and `IndexedDB` established by an interactive login. Today Agent Harbor
treats browser profiles as **per-user, per-machine** and does not move them between
executors ([Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md): "Profiles
generally do not port across different machines/OSes"). That forces a fresh interactive
login on every executor and blocks the availability and multi-OS-testing wins of a single
logged-in account shared across the fleet.

This spec defines how to **capture a browser session as a portable, encrypted
`SessionBundle`, sync it through the vault like any agent credential, and re-inject it on
another executor** — and, just as importantly, where this is **impossible by design** and
must fall back to re-authentication or executor routing.

It is the persistence/portability substrate consumed by
[Credential-Automation.md](Credential-Automation.md) for cookie-based provider
credentials, and it extends the existing `browser-credentials-migration` crate (today a
same-machine cookie importer) into a cross-executor mechanism.

This spec covers only the **browser cookie session** kind in that document's credential-kind
taxonomy (§"Credential kinds and multi-executor strategy"). Rotating OAuth tokens are _not_
migrated — they are per-executor lineages recovered by re-running the login flow. A session
migration grants the same access as the original login, so the migratability verdict and the
target executor are surfaced under the unattended-authentication **autonomy dial**, and — for a
provider whose session is device-bound — migration is refused in favor of per-executor re-auth.

## The key insight

On-disk cookie encryption (Chrome **App-Bound Encryption**, macOS **Keychain**, Linux
keyring) is **not** the fundamental blocker for our case, because Agent Harbor controls
the source executor where the profile _and its OS keys_ live. Any browser will surrender
its cookies in **cleartext** once we drive it:

- **CDP** `Network.getAllCookies` / `Storage.getCookies` return **decrypted** httpOnly
  values, because the request goes to the running browser process (which holds the key),
  not to the encrypted on-disk DB — sidestepping App-Bound Encryption entirely.
- **Playwright** `context.storageState({ indexedDB: true })` returns a portable JSON
  snapshot of **cookies + localStorage + IndexedDB + OPFS + virtual WebAuthn credentials**
  (only `sessionStorage` is excluded), and is documented as reusable across machines.

So the rule is: **never copy encrypted blobs across machines** (the target's OS key
differs, so they are undecryptable there). Instead **decrypt/dump to cleartext on the
source, transport the sealed cleartext bundle through the vault, and inject on the
target.**

## The hard ceilings (cannot be overcome by extraction)

1. **Device-Bound Session Credentials (DBSC)** and equivalents (Microsoft Entra token
   protection, passkey-bound sessions). Chrome binds the session to a TPM-held private key
   and the server only refreshes short-lived cookies on proof of possession; a copied
   cookie is **useless on another device by design**. DBSC reached GA on Windows in Chrome
   146 (2026) and is default-on for Google/Workspace accounts and spreading. For a
   DBSC-protected session, migration is **impossible** — the bundle is marked
   `DeviceBound` and the fallback is per-executor re-auth or routing to the holding
   executor.
2. **Device-fingerprint + IP anti-fraud** (banks, some social/LLM providers). Even a valid
   migrated cookie arrives on a new device fingerprint and egress IP, which can trigger
   step-up auth or session kill. Partial mitigations: carry the profile's **stable
   fingerprint** (the `fingerprint` block already in Agent-Browser-Profiles v2 metadata)
   and pin egress IP via a proxy (the Mechanism-B egress broker in
   [Restricted-Sessions-and-Credential-Isolation.md](Restricted-Sessions-and-Credential-Isolation.md)).
   Reduces friction; does not guarantee success for the strictest sites.

Both ceilings are **detected and surfaced**, never silently ignored: a bundle that cannot
be trusted to migrate is labeled as such and the credential is handled by re-auth.

## The `SessionBundle`

A provider-agnostic, versioned, portable session artifact:

```
SessionBundle {
  origins:      [Origin],            // scheme+host the bundle is scoped to
  cookies:      [Cookie],            // name/value/domain/path/expiry/secure/httpOnly/sameSite
  local_storage:   { origin -> [(key, value)] },
  indexed_db:      { origin -> opaque snapshot }?,   // optional; large
  fingerprint:  Fingerprint,         // UA/viewport/timezone/locale/platform (from profile v2)
  migratability: Migratable | DeviceBound | Unknown,
  provenance:   { captured_on_executor, captured_at, verify_status },
  expiry_hint:  DateTime?,           // soonest cookie/token expiry, best-effort
}
```

It is sealed as a vault object of kind `browser-session` (envelope-encrypted like every
credential), synced by `ah-vault-sync`, and — when shared — signed by the authorized
refresher (the M7 provenance rule) exactly as token credentials are.

## Collectors (source → bundle)

Two collectors, selected by what the source is:

### Collector A — AH-managed agent profiles (the common case)

AH profiles are Chromium driven by Playwright, so capture is a single
`context.storageState({ indexedDB: true })` against the profile, normalized into a
`SessionBundle`. This is the mechanism the refresh scheduler uses to persist a session
after a successful (re)login, and to move it between executors. Browser-agnostic across
Playwright's Chromium / Firefox / WebKit builds.

### Collector B — import from the user's _personal_ browser (onboarding / zero-friction)

Two techniques, best-effort, same-machine (the OS key lives there):

- **File + decrypt** — the existing `browser-credentials-migration` path, extended for the
  current encryption schemes: Windows Chrome **App-Bound v20** (via the elevation COM
  interface), macOS **Keychain "Safe Storage"** (AES-128-CBC; may prompt), macOS
  **Safari** `Cookies.binarycookies` (requires Full Disk Access / TCC), Linux v10/v11.
  Prior-art crates to port or study: `rookie`, `cookie-scoop`, `decrypt-cookies`
  (HackBrowserData), `SweetCookieKit`.
- **Launch-and-dump via CDP** — the more robust path that beats App-Bound Encryption:
  copy the profile to a throwaway `--user-data-dir` (**required on Chrome 136+**, which
  refuses `--remote-debugging-port` on the default profile), launch a fresh Chrome with
  the debugging port, and read cleartext via `Storage.getCookies`.

Both feed the same `SessionBundle`, so downstream code is source-agnostic.

## Injector (bundle → target profile)

On the target executor: create a fresh Chromium context/profile, apply the bundle via
`context.addCookies()` + a localStorage/IndexedDB seed (Playwright `storageState` on
context creation), apply the fingerprint, then **verify** with the provider's
`verifyLogin`. On verify failure the injection is discarded and the credential falls back
to re-auth — a migrated-but-rejected session is never treated as valid.

## Per-browser support matrix

| Family                                         | Import from disk                         | Drive + dump (CDP/Playwright)          | Notes                                                 |
| ---------------------------------------------- | ---------------------------------------- | -------------------------------------- | ----------------------------------------------------- |
| Chromium (Chrome, Edge, Brave, Opera, Vivaldi) | ✓ (Win App-Bound via COM)                | ✓ best                                 | Chrome 136 debug-port restriction on personal profile |
| Firefox / LibreWolf                            | ✓ (`cookies.sqlite` plaintext)           | ✓ via Playwright                       | simplest cross-machine                                |
| Safari (macOS)                                 | ✓ `binarycookies` + Keychain (needs FDA) | ✗ (no CDP; Playwright-WebKit ≠ Safari) | import-only                                           |

## Security

- Bundles are **plaintext session state**; they are only ever at rest inside the vault
  envelope (never written unencrypted outside a live browser profile) and, when shared,
  carry the authorized-refresher signature.
- A migrated session grants the same access as the original login; migratability and the
  target executor are surfaced in the disclosure so the user grants it knowingly (aligns
  with the propose→consent model in
  [Restricted-Sessions-and-Credential-Isolation.md](Restricted-Sessions-and-Credential-Isolation.md)).
- **No silent truncation**: `DeviceBound`/`Unknown` migratability, and any dropped
  origins/cookies during capture, are recorded on the bundle and shown, so "migrated"
  never overstates what actually moved.

## Milestones

Delivered as milestones **M5** (AH-profile capture + inject + vault object + DBSC gate) and
**M6** (personal-browser import hardening) of
[`Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org).

## Related specs

[Credential-Automation.md](Credential-Automation.md) ·
[Agent-Browsers/Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md) ·
[Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md) ·
[Restricted-Sessions-and-Credential-Isolation.md](Restricted-Sessions-and-Credential-Isolation.md) ·
[Browser-Automation/Browser-Command.md](Browser-Automation/Browser-Command.md) ·
[Computer-Use/Computer-Use.md](Computer-Use/Computer-Use.md).
