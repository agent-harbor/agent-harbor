# browser-credentials-migration

Cross-browser cookie and credential extraction, conversion, and migration.

## Purpose

This crate provides a **browser-agnostic abstraction** over cookie storage,
enabling cookie migration between different browser families. The primary
use case is migrating authenticated sessions from a user's personal browser
into an [Agent Browser Profile][abp-spec] so that headless automation tools
(`ah ask`, `ah research`) can reuse existing logins without a manual setup
step.

[abp-spec]: ../../specs/Public/Agent-Browsers/Agent-Browser-Profiles.md

## Browser families

Browsers are grouped by their cookie storage format:

| Family       | Browsers                                      | Storage format                                     | Read    | Write |
| ------------ | --------------------------------------------- | -------------------------------------------------- | ------- | ----- |
| **Chromium** | Chrome, Chromium, Edge, Brave, Opera, Vivaldi | SQLite `cookies` table, OS-encrypted               | Yes     | Yes   |
| **Firefox**  | Mozilla Firefox                               | SQLite `cookies.sqlite` / `moz_cookies`, plaintext | Yes     | No    |
| **Safari**   | Apple Safari (macOS only)                     | Binary cookies + Keychain                          | Planned | No    |

### Encryption handling

Chromium encrypts cookie values with an OS-level key (DPAPI on Windows,
Keychain on macOS, GNOME Keyring or a hardcoded key on Linux). When
migrating between Chromium profiles **on the same machine and user**,
encrypted blobs are copied verbatim -- no decryption is needed.

Firefox stores cookie values in plaintext. When writing a Firefox cookie
into a Chromium database, it goes into the `value` column with an empty
`encrypted_value`. Chromium reads plaintext values natively when no
encrypted blob is present.

## Core API

### Traits

- **`CookieReader`** -- read cookies filtered by domain from any browser.
- **`CookieWriter`** -- write cookies to a target profile (Chromium only,
  since agent profiles always use Chromium via Playwright).

### Types

- **`Cookie`** -- normalized, browser-agnostic cookie representation.
- **`CookieValue`** -- `Plaintext(String)` or `ChromiumEncrypted { .. }`.
- **`BrowserFamily`** -- `Chromium`, `Firefox`, `Safari`.
- **`BrowserInstallation`** / **`BrowserProfileInfo`** -- discovered browsers.
- **`MigrationReport`** -- counts and warnings from a migration.

### Functions

- **`discover_browsers()`** -- scan the system for installed browsers and
  their profiles.
- **`migrate_cookies(source, target, domains)`** -- read cookies matching
  the given domains from `source`, write them to `target`.

## Usage

```rust
use browser_credentials_migration::{
    self as bcm,
    chromium::ChromiumCookieStore,
    CookieReader, CookieWriter,
};

// Discover what's installed
for browser in bcm::discover_browsers() {
    println!("{} ({:?})", browser.name, browser.family);
    for profile in &browser.profiles {
        println!("  {} -> {}", profile.name, profile.path.display());
    }
}

// Migrate cookies from user's Chrome to an agent profile
let source = ChromiumCookieStore::new(
    "/home/user/.config/google-chrome/Default",
);
let target = ChromiumCookieStore::new(
    "/home/user/.local/share/agent-browser-profiles/default/browsers/chromium/Default",
);
let report = bcm::migrate_cookies(
    &source, &target,
    &[".chatgpt.com", ".openai.com", ".claude.ai"],
)?;
println!("Migrated {} cookies", report.cookies_written);
```

## Integration tests

The crate includes end-to-end integration tests that use Playwright to
drive real browsers against a local cookie test server. These tests verify
that cookies set by a real browser are correctly read, migrated, and usable
in the target profile.

See [Browser-Credentials-Migration-E2E-Test.md](../../docs/Browser-Credentials-Migration-E2E-Test.md)
for the full test design and coverage matrix.

### Running integration tests

```bash
# Unit tests (always, no browser required)
cargo test -p browser-credentials-migration

# E2E integration tests (Node.js + Playwright provided by nix flake)
cargo test -p browser-credentials-migration --test e2e_migration
```
