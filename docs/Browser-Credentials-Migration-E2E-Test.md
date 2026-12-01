# Browser Credentials Migration -- E2E Test Design

## Goal

Verify that the `browser-credentials-migration` crate correctly reads
cookies written by **real browsers**, migrates them to a target Chromium
profile, and that the target profile **sends the expected cookies** when a
browser session is opened with it.

This goes beyond unit tests (which use hand-built SQLite fixtures) by
exercising the full pipeline: real browser engine -> real cookie storage ->
Rust reader -> Rust writer -> real browser engine -> HTTP verification.

## Architecture

```
                   ┌────────────────────┐
                   │  Cookie Test Server │  (Node.js HTTP server)
                   │  localhost:<port>   │
                   └──────┬───────┬─────┘
                          │       │
              GET /set    │       │  GET /check
              ┌───────────┘       └───────────┐
              ▼                               ▼
   ┌─────────────────┐             ┌─────────────────┐
   │  Source Browser  │             │  Target Browser  │
   │  (Chromium /     │   migrate   │  (Chromium)      │
   │   Firefox /      │──────────>  │                  │
   │   WebKit)        │   (Rust)    │                  │
   └─────────────────┘             └─────────────────┘
   temp profile dir                 temp profile dir
```

### Components

1. **Cookie Test Server** (`test-harness/cookie-test-server.ts`)
   - Minimal HTTP server on localhost with dynamic port.
   - `GET /set-cookies` -- responds with `Set-Cookie` headers covering
     every cookie variant (session, persistent, HttpOnly, SameSite, domain
     vs host-only, path-scoped, special characters).
   - `GET /check-cookies` -- returns a JSON object listing all cookies the
     browser sent in the request; `GET /subpath/check` does the same under
     `/subpath`.
   - `GET /health` -- readiness probe.

2. **Profile Population Script** (`test-harness/populate-profile.ts`)
   - CLI script: `--browser chromium|firefox|webkit --profile <path> --url <server>`
   - Launches a Playwright persistent context with the given profile dir.
   - Navigates to `/set-cookies` to populate the profile's cookie store.
   - Closes the browser so that cookies are flushed to disk.

3. **Profile Verifier** (`test-harness/verify-profile.ts`)
   - CLI script: `--browser chromium --profile <path> --url <server>`
   - Launches a Playwright persistent context with the target profile.
   - Navigates to `/check-cookies` and to `/subpath/check`, and reads both
     JSON responses.
   - Prints the result to stdout for the Rust test to parse.

4. **Rust Integration Tests** (`tests/e2e_migration.rs`)
   - Orchestrates the full pipeline for each browser in the test matrix.
   - Spawns the cookie server, populates source profiles, runs migration
     via `migrate_cookies()`, then verifies with the target profile.

## Cookie Varieties Tested

The test server sets the following cookie types to ensure comprehensive
coverage:

| Cookie name       | Attributes                                     | Purpose                           |
| ----------------- | ---------------------------------------------- | --------------------------------- |
| `session_tok`     | `Path=/; HttpOnly; Max-Age=86400`              | HttpOnly persistent cookie        |
| `persistent_tok`  | `Path=/; Max-Age=86400`                        | Basic persistent cookie           |
| `secure_tok`      | `Path=/; Secure; Max-Age=86400`                | Secure flag (localhost exemption) |
| `httponly_tok`    | `Path=/; HttpOnly; Max-Age=86400`              | HttpOnly flag                     |
| `samesite_none`   | `Path=/; SameSite=None; Secure; Max-Age=86400` | SameSite=None                     |
| `samesite_lax`    | `Path=/; SameSite=Lax; Max-Age=86400`          | SameSite=Lax                      |
| `samesite_strict` | `Path=/; SameSite=Strict; Max-Age=86400`       | SameSite=Strict                   |
| `path_scoped`     | `Path=/subpath; Max-Age=86400`                 | Path-restricted cookie            |
| `special_chars`   | `Path=/; Max-Age=86400` (value `=;&`)          | Special characters in value       |
| `domain_cookie`   | `Domain=localhost; Path=/; Max-Age=86400`      | Explicit domain cookie            |
| `long_value`      | `Path=/; Max-Age=86400` (512-byte value)       | Large cookie value                |

All cookies include `Max-Age=86400` because Chromium deletes session cookies
(those without `Max-Age`/`Expires`) from its SQLite database on shutdown.

## Browser Test Matrix

| Source browser | Target browser | Platforms         | Value transfer    |
| -------------- | -------------- | ----------------- | ----------------- |
| Chromium       | Chromium       | Linux, macOS, Win | Encrypted blobs   |
| Firefox        | Chromium       | Linux, macOS, Win | Plaintext → value |
| WebKit         | Chromium       | macOS only        | Future (stub)     |

### Platform-conditional execution

- **Chromium and Firefox** tests run on all platforms.
- **WebKit** tests run only on macOS (`cfg!(target_os = "macos")`).
- If a browser is not available (Playwright can't find it), the test is
  skipped with a warning rather than failing.

## Test Lifecycle

For each `(source_browser, target_browser)` pair:

```
1. Create temp dirs: source_profile/, target_profile/
2. Start cookie test server → get port
3. Run populate-profile.ts --browser <source> --profile <source_dir> --url http://localhost:<port>
4. Assert: source cookie DB exists and is non-empty
5. Instantiate CookieReader for source browser
6. Read cookies with domain filter ["localhost"]
7. Assert: expected cookie names present, attributes correct
8. Instantiate CookieWriter for target (Chromium)
9. Write cookies to target profile
10. Run verify-profile.ts --browser chromium --profile <target_dir> --url http://localhost:<port>
11. Parse JSON output from verify script
12. Assert: every root-path cookie received at /check-cookies; path_scoped
    received at /subpath/check and absent from /check-cookies
13. Cleanup temp dirs and stop server
```

## Running

```bash
# Run E2E tests (Node.js + Playwright provided by nix flake)
cargo test -p browser-credentials-migration --test e2e_migration

# Run with logging
RUST_LOG=debug cargo test -p browser-credentials-migration --test e2e_migration -- --nocapture

# Run a specific browser pair
cargo test -p browser-credentials-migration --test e2e_migration chromium_to_chromium
```

## CI Integration

The nix flake provides all required dependencies (Node.js, Playwright
browser binaries). The tests run as part of the normal `cargo test` suite.

## Future Work

- **Safari/WebKit reader**: Implement `CookieReader` for WebKit's cookie
  storage format and enable the WebKit→Chromium migration test.
- **Cookie expiry validation**: Verify that expiry timestamps survive
  migration correctly (Chromium uses microseconds since 1601-01-01,
  Firefox uses seconds since 1970-01-01).
- **Concurrent profile access**: Test that migration works when the source
  browser is still running (read-only SQLite access with WAL mode).
- **Encrypted value decryption**: For cross-machine migration, implement
  Chromium cookie decryption using OS keyring APIs.
