---
title: Credential Minting & Sync (authenticated-browser → vault → remote server)
status: Draft
last_updated: 2026-11-25
related:
  - Credential-Automation.md
  - Hard-Credential-Enrollment-and-Transfer.md
  - Browser-Session-Migration.md
  - Email-Login-Link-Forwarding.md
  - CLI/credentials.md
---

# Credential Minting & Sync

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ4, CRED-AREQ5, CRED-AREQ6, CRED-AREQ9
([Credential-Automation.md § Authoritative Requirements](Credential-Automation.md#authoritative-requirements)).

## Overview

Agent Harbor turns an interactive sign-in — or an existing set of personal browser profiles — into
durable, vault-sealed credentials and synchronizes them across the developer's executors:

1. **Mint or capture soft credentials (including batch import from personal browser profiles)** — a
   long-lived issued token (`CredentialKind::LongLivedIssuedToken`, such as Claude's ~1-year
   `setup-token`), a portable browser session (`CredentialKind::BrowserSession` packaged as a
   `Migratable` `SessionBundle`), or an OAuth token pair (`CredentialKind::RotatingToken`) — and
   **sync** them to the remote servers and executors that run sessions. Syncing soft credentials
   serves two purposes:
   - **Immediate warm start:** remote CLI coding agents and web/browser chat sessions start
     immediately with an already-authenticated token or browser profile, without paying per-session
     login latency or triggering provider anti-bot step-up challenges.
   - **Soft-credential-only posture (`LoginAutonomy::HumanAlways`):** developers who prefer never
     to hand hard credentials (TOTP seeds, passkeys, email forwarding channels) to Agent Harbor can
     authenticate manually or sync from their personal browser profiles, distribute the resulting
     soft credentials across their fleet, and re-mint or re-import when Agent Harbor notifies them
     of impending expiry.
2. **Optionally enroll and sync hard credentials** (`LoginAutonomy::StoredFactors`) — a TOTP seed,
   AH-managed soft-passkey, or least-privilege email magic-link channel — so that when a soft
   credential eventually expires, Agent Harbor can re-authenticate and mint a fresh soft credential
   unattended. For power users managing many accounts across multiple browser profiles, Agent Harbor
   uses its browser (`ah browser`) and desktop (`ah desktop`) automation to batch-enroll hard
   credentials such as sender-scoped email magic-link forwarding rules.

CLI command syntax and flags for `ah credentials mint`, `scan`, `import`, `push`, `pull`, and `sync`
are specified in [CLI/credentials.md](CLI/credentials.md).

## Implementation Status

| Component                                                                                     | Status | Notes                                                                                                                                                                                                                                                                                                                                                                                   |
| --------------------------------------------------------------------------------------------- | ------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah credentials mint --provider claude\|codex\|gemini` (provider CLI)                         | ✓      | [`mint.rs`](../crates/ah-cli/src/credentials/mint.rs): wraps `claude setup-token`, `codex login`, and Gemini OAuth in an isolated temp HOME; supports `--from-stdin`/`--from-file`                                                                                                                                                                                                      |
| Registry ⇄ vault envelope bridge (`ah-registry-credential/v1`)                                | ✓      | [`vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs), [`vault_payload.rs`](../crates/ah-credentials/src/vault_payload.rs)                                                                                                                                                                                                                                              |
| Open-server blind relay (`/api/v1/vault/objects*`) and `push` / `pull`                        | ✓      | [`vault_objects.rs`](../crates/ah-rest-server/src/handlers/vault_objects.rs), [`sync.rs`](../crates/ah-cli/src/credentials/sync.rs)                                                                                                                                                                                                                                                     |
| Launch projection for minted Claude `setup-token` and Gemini OAuth                            | ✓      | Projects `CLAUDE_CODE_OAUTH_TOKEN` (with `ANTHROPIC_API_KEY` blanked) and `$HOME/.gemini/{oauth_creds,google_accounts,settings}.json`                                                                                                                                                                                                                                                   |
| Portable `SessionBundle` vault sealing and cross-executor injection                           | ⚠     | [`session.rs`](../crates/browser-credentials-migration/src/session.rs) (M7); verify-failure discard e2e pending                                                                                                                                                                                                                                                                         |
| Multi-profile personal browser discovery (`ah credentials scan --browsers`)                   | ✓      | [`scan.rs`](../crates/browser-credentials-migration/src/scan.rs): read-only Chromium-family + Firefox-family survey (M20); Safari planned                                                                                                                                                                                                                                               |
| 1:1 multi-profile browser import (`import --from-browser`)                                    | ✓      | M20 chunks 2-3: [`import_browser.rs`](../crates/ah-cli/src/credentials/import_browser.rs); vault object is the managed-profile `browser-profile` object carrying the session cookies; a separate `browser-session` SessionBundle object is not produced (see Sync Policy by Credential Tier)                                                                                            |
| Sync policy by tier: device-bound refusal, enrolled hard-factor sync, per-credential outcomes | ✓      | M21: [`sync_policy.rs`](../crates/ah-cli/src/credentials/sync_policy.rs); tests `credentials_sync_policy_m21.rs`, `vault_objects_relay.rs`                                                                                                                                                                                                                                              |
| CDP-attached consent mint (`mint --browser-profile`, `import --mint-tokens`)                  | ◐      | [`cdp_mint.rs`](../crates/ah-credentials/src/cdp_mint.rs): hermetic against the mock provider; live consent page unverified (operator step)                                                                                                                                                                                                                                             |
| Full-login consent mint, custody and launch materialization (`mint --full-login`)             | ◐      | CLD-M1 part 1: [`claude_full_login.rs`](../crates/ah-credentials/src/claude_full_login.rs); hermetic (mock provider, real Chromium); email re-login [`claude_full_relogin.rs`](../crates/ah-credentials/src/claude_full_relogin.rs) hermetic; live claude.ai pages and locators unverified (operator step)                                                                              |
| Daemon background sync materialization, deletion tombstones and encrypted-at-rest launch read | ✓      | Self-Hosted-Fleet M7 (AH-M14): [`sync.rs`](../crates/ah-cli/src/credentials/sync.rs) `run_background_pass`, [`vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs); tests `fleet_credentials_m7.rs`                                                                                                                                                                      |
| Email-Channel inbound bridge + two-tier automated magic-link forwarding setup                 | ◐      | Correlation engine in [`email_link.rs`](../crates/ah-credentials/src/email_link.rs) (✓); inbound bridge (✓, CM4); login-mailbox broker wiring (✓, CM5 / Inbound Email M3B); Tier-1 playbooks (`--mode playbook`) and Tier-2 web-mail agent setup (`--mode agent-interactive`) tested against hermetic mocks; live runs, `--mode auto` and the hosted inbound adapter remain (M23 / CM5) |
| `LoginRequest` overdue `expiresAt` sweeper and resume guard                                   | ⚠     | Sweeper runs for the default tenant (`run_login_request_expiry_sweep`); the hosted sweep across organizations and the resume guard are M24 / CM6                                                                                                                                                                                                                                        |

## Soft-Credential Minting and Capture

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ9.

### Open-Crate Browser-Automation Boundary

Browser-driving algorithms for credential acquisition and consent (CDP attach, login and token-mint
DOM sequences, and email-forwarding setup playbooks) reside in the **open, non-commercial modules**
(`ah-credentials`, provider adapters, and open browser-automation crates) rather than behind the
`platform` submodule:

- **Provider-CLI minting (✓):** `ah credentials mint` invokes the provider's own mint/login CLI
  (`claude setup-token`, `codex login`, or Gemini "Login with Google") inside an isolated temporary
  `HOME` so the developer's personal configuration is untouched, captures the emitted credential,
  writes it to the credential registry, and seals it into the local vault when a vault is
  initialized on the device.
- **BYO-profile and AH-driven CDP minting (◐ M20 chunk 3, see [CDP-Attached Consent Mint](#cdp-attached-consent-mint-cm3)):** When the developer is already signed
  in to the provider in a daily browser profile (`--from-browser` / `--profile-dir`) or an
  AH-managed browser profile, Agent Harbor drives the OAuth consent or token-mint DOM in that
  authenticated profile without a fresh login ceremony, and captures the resulting
  `LongLivedIssuedToken` and/or portable `SessionBundle`.

### Minting Flow (`claude setup-token`)

1. Resolve the target environment (isolated temporary `HOME`, BYO browser profile, or AH-managed
   profile directory).
2. **Run the provider mint:** invoke `claude setup-token` (or read an already-minted token via
   `--from-stdin` / `--from-file`). Because the browser profile is authenticated, the developer (or
   Agent Harbor's CDP consent driver) approves the OAuth consent once and Agent Harbor captures the
   emitted `CLAUDE_CODE_OAUTH_TOKEN` (`sk-ant-...`) and expiry metadata.
3. **Register and seal:** write the account to the local credential registry (`accounts.toml` +
   `keys/{account}/claude.json`) as `CredentialKind::LongLivedIssuedToken` and seal it into
   the local vault via `vault_bridge::seal_account`.

   **Seal convergence (M20; wider convergence is M22 in
   [Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md)).** The only
   encrypted copy a mint creates (any provider, any path: provider CLI, `--from-stdin`, CDP,
   `import --mint-tokens`) is the `ah-vault` object: the credential sealed under a fresh DEK with the
   committing XChaCha20-Poly1305 AEAD of `ah-vault-crypto`, the DEK wrapped under the UMK (protected
   by the passphrase and the Secret Key, 2SKD). A mint never writes the legacy passphrase-only
   `keys/{account}/{agent}.enc` envelope of `ah-credentials/crypto.rs`:
   - `mint --encrypted` is **refused** before anything is minted, with an error naming the vault as
     the encrypted store. Falling back to the legacy envelope would silently write a weaker,
     passphrase-only file, and the registry still has no vault-sealed file format (an
     encrypted entry's credential is read from its vault object at launch instead,
     Self-Hosted-Fleet.md § 3.6.4).
   - Re-minting into an account the registry records as encrypted at rest (a legacy `.enc`) is
     **refused** with the remedy (`ah credentials decrypt <account>` to move it to the plaintext
     launch file by explicit user action, or mint under a new name). A mint never rewrites or
     removes the legacy file.
   - **No vault on the device:** the mint still succeeds, because the registry launch file is what
     `ah agent start --account` reads. The token is then held only in the plaintext
     `keys/{account}/claude.json` (mode 0600, as `add` does without `--encrypted`), and stderr says
     that nothing was sealed and that `ah credentials init` creates the vault. No weaker _envelope_
     is ever written.
   - Legacy `.enc` credentials already on disk keep reading. Migrating them on first read onto the
     vault stack is M22 (`test_credentials_are_stored_through_the_ah_vault_stack`).

4. **Launch projection:** when `ah agent start --account` launches Claude Code with a setup-token
   account, Agent Harbor exports `CLAUDE_CODE_OAUTH_TOKEN` and explicitly blanks `ANTHROPIC_API_KEY`
   so a host environment variable cannot shadow the subscription token. For Gemini OAuth accounts,
   Agent Harbor materializes `$HOME/.gemini/{oauth_creds,google_accounts,settings}.json` in the
   managed home.

### CDP-Attached Consent Mint (CM3)

Serves: CRED-AREQ2, CRED-AREQ3.

This is the case where the account owner, present at their own machine, already has a signed-in
browser profile and wants a `LongLivedIssuedToken` without copying a token by hand. Agent Harbor
attaches to that profile over the
[Chrome DevTools Protocol](https://chromedevtools.github.io/devtools-protocol/) and clicks through
the provider's own CLI-token consent page for the user's own account. It adds no sign-in, no
credential entry and no bypass of any step-up the provider asks for.
The driver is `ah_credentials::cdp_mint`, an open module.

**Inputs.** An authenticated profile, one of:

- `--browser-profile <NAME>`: a managed Agent Browser Profile, for example one created by
  `ah credentials import --from-browser`. Its `browsers/chromium` directory is the browser's
  user-data directory, and the profile's `.ah-browser.lock` is held for the run.
- `--profile-dir <DIR>`: a Chromium-family user-data directory. A directory with a live
  `SingletonLock` (a running browser owns it) is refused rather than shared.

and the consent page's address: `--consent-url <URL>` (env `AH_MINT_CONSENT_URL`). No built-in
default exists for a real provider until its consent page has been verified live (see
[Live Verification](#cm3-live-verification)), so a mint without one fails closed.

**Attach.** Agent Harbor starts the Chromium-family browser on that user-data directory with
`--remote-debugging-port=0` (an ephemeral port that Chromium binds on loopback only; Agent Harbor
never passes `--remote-debugging-address`), with background networking, sync, component updates and default apps disabled so the browser does nothing but the consent, reads the port and browser endpoint from the
`DevToolsActivePort` file Chromium writes in the user-data directory (a stale file from an earlier
run is removed first), and opens one WebSocket to that endpoint. It takes the tab the browser opened itself (`Target.getTargets`; `Target.createTarget` only if there
is none), attaches with `Target.attachToTarget` (`flatten: true`) and from then on uses only
`Page.bringToFront`, `Page.navigate`, `Runtime.evaluate` and `Input.dispatchMouseEvent`. It never calls a
cookie, storage, password or network-inspection method, never reads `Login Data`, and never
exports a passkey. The browser's stdin, stdout and stderr are null, so a run never touches the
terminal's modes, and the browser is terminated (`Browser.close`, then kill after a grace period)
whatever the outcome.

**Drive.** The consent page is driven through a fixed contract of `data-testid` hooks, evaluated
by one read-only script per poll:

| Hook                     | Meaning                                                                   |
| ------------------------ | ------------------------------------------------------------------------- |
| `consent-login-required` | The profile is not signed in (the provider asks for a login).             |
| `consent-account`        | The page shows a signed-in account (presence only; its text is not read). |
| `consent-approve`        | The one button that approves the CLI-token grant.                         |
| `consent-error`          | The provider refused the grant.                                           |
| `issued-token`           | The element whose text is the issued token.                               |

Steps: navigate to the consent URL; wait until the page is `complete` and is in a recognised
state; require the final origin to equal the consent URL's origin; require exactly one
`consent-approve` and at least one `consent-account`; click the approve button's centre with real
mouse events (`isTrusted`); wait for `issued-token` (or `consent-error`); read that element's text
only; check it has the provider's token shape (`sk-ant-` followed by at least 13 token characters
for Claude). The token is held in a redacted, zeroing wrapper, is never logged and never appears
in an error.

**Fail closed.** Agent Harbor never guesses. Each of these stops the run with a distinct error that
ends with a manual-paste fallback hint (`ah credentials mint --provider claude --token-stdin`,
or the CM1 `claude setup-token` flow):

| Condition                                                                                                                 | Error                |
| ------------------------------------------------------------------------------------------------------------------------- | -------------------- |
| `consent-login-required` shown, or the page left the consent origin                                                       | `NotSignedIn`        |
| neither a login nor a single approve button plus an account within the timeout, or a token already shown before any click | `UnexpectedPage`     |
| `consent-error` shown after the click                                                                                     | `ConsentRefused`     |
| no `issued-token` within the timeout                                                                                      | `NoTokenIssued`      |
| the token text does not have the provider's token shape                                                                   | `MalformedToken`     |
| the browser did not start, exited, or the DevTools endpoint did not answer                                                | `Browser`/`Protocol` |

**Capture and seal.** The token is stored exactly as in CM1: a registry account whose credential is
`CredentialKind::LongLivedIssuedToken` (`keys/{account}/claude.{json,enc}`), then sealed into the
vault when this device has one.

**Account-uniqueness probe.** Before the token is stored, one request is made with it:
`POST {probe-base}/v1/messages` (`--probe-url`, env `AH_MINT_PROBE_BASE_URL`; default
`https://api.anthropic.com`) with `Authorization: Bearer <token>`, `anthropic-version`,
`anthropic-beta: oauth-2025-04-20` and a one-token Haiku request body. A `200` whose
`anthropic-organization-id` response header is present proves the token works and names its
organization. Any other outcome is `ProbeFailed` and the token is not stored. The token is only
sent to a probe base that is `https`, or `http` on a loopback address. The probe base is
fixed by the operator's flag or environment alone: nothing the consent page shows can choose it,
and redirects are not followed (a redirect would carry the `Authorization` header elsewhere).
Reports show a short
SHA-256 fingerprint of the organization identifier, never the identifier itself.

#### CM3 live verification

The hermetic mock provider (`ah-cred-test-server`) serves `GET /consent/token` and
`POST /consent/token` with exactly the hooks above, and answers the probe with the organization of
the account the token was issued to. That proves the driver, the fail-closed paths and the sealing
against real Chromium, not the live provider's page. The real consent page's address and DOM are
verified by the operator on their workstation (the steps are in the M20 milestone) before a real
provider adapter ships a default consent URL.

### Full-Login Consent Mint and Custody (CLD-M1)

Serves: CLD-AREQ6 ([3rd-Party-Agents/Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md)), CRED-AREQ2,
CRED-AREQ4.

A `setup-token` is inference-only: Claude Code's cloud sessions, teleport and the cloud-session HTTP
API refuse it (`Unable to get organization UUID`). They need Claude Code's **full** claude.ai login,
the `claudeAiOauth` object with `user:profile` and `user:sessions:claude_code`
([Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md) Q40 calls this shape
`HeldLoginShape::ClaudeAiOauth`). This section is how Agent Harbor obtains one without a person at
the terminal, keeps it with a single holder, hands it to a launch, and gets a new one when it dies.

**Claude Code's own grant (read from Claude Code 2.1.322).** `claude auth login --claudeai` is an
OAuth 2.0 authorization-code grant with PKCE ([RFC 7636](https://www.rfc-editor.org/rfc/rfc7636),
`S256`):

| Step      | Claude Code 2.1.322                                                                                                                                                                                                                                                                                                                                            |
| --------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Authorize | `GET https://claude.com/cai/oauth/authorize?code=true&client_id=…&response_type=code&redirect_uri=…&scope=…&code_challenge=…&code_challenge_method=S256&state=…`, which answers `307` to `https://claude.ai/oauth/authorize?…` (the same query) for everyone (measured 2026-12-10); the bundle declares `CLAUDE_AI_ORIGIN: "https://claude.ai"` beside the URL |
| Client id | `9d1c250a-e61b-44d9-88ed-5944d1962f5e` (`ah_credentials::claude::CLAUDE_OAUTH_CLIENT_ID`)                                                                                                                                                                                                                                                                      |
| Scope     | `org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload user:plugins`; the grant answers with the scopes actually given (a Max login on 2026-11-16 recorded all of them except `org:create_api_key`)                                                                                                       |
| Redirect  | `http://localhost:<port>/callback` (a loopback listener of the CLI), or the manual `https://platform.claude.com/oauth/code/callback`, which shows `<code>#<state>` for pasting                                                                                                                                                                                 |
| Exchange  | `POST https://platform.claude.com/v1/oauth/token`, JSON `{grant_type: "authorization_code", code, redirect_uri, client_id, code_verifier, state}`                                                                                                                                                                                                              |
| Profile   | `GET https://api.anthropic.com/api/oauth/profile` with the new access token: account, organization (`uuid`, `organization_type`, `rate_limit_tier`), from which Claude Code derives `subscriptionType` and `rateLimitTier`                                                                                                                                     |
| Refresh   | the same token endpoint, JSON `{grant_type: "refresh_token", refresh_token, client_id, scope}`; the refresh token rotates (already implemented for held logins, [Remote-LLM-Proxy-Held-Logins.md § Refreshing a held login](Remote-LLM-Proxy-Held-Logins.md#refreshing-a-held-login))                                                                          |

`claude auth login` also accepts `CLAUDE_CODE_OAUTH_REFRESH_TOKEN` with `CLAUDE_CODE_OAUTH_SCOPES`
(required with it) and an optional `CLAUDE_CODE_OAUTH_CLIENT_ID`: it then skips the browser,
refreshes that token once, fetches the profile and stores the resulting full login in its
configuration directory ("The refresh token in CLAUDE_CODE_OAUTH_REFRESH_TOKEN was used for this
attempt and cannot be used again"). Only `claude auth login` reads these variables; a plain `claude`
or `claude --cloud` ignores them. Whether this works live with a vault-held token is CLD-M1's first
test, recorded in [Claude-Code-Web.md § Credentials](3rd-Party-Agents/Claude-Code-Web.md#credentials).

**Mint (`ah credentials mint --provider claude --full-login --browser-profile <NAME>`).** Agent
Harbor runs that grant itself instead of running `claude auth login`, so no Claude Code
configuration directory ever holds the refresh token:

1. Generate the PKCE verifier and challenge and a random `state`; bind a loopback listener on
   `127.0.0.1` on an ephemeral port; build the authorize URL above with
   `redirect_uri=http://localhost:<port>/callback`.
2. Drive the consent page in the account's AH-managed Agent Browser Profile with the CDP driver of
   [§ CDP-Attached Consent Mint](#cdp-attached-consent-mint-cm3) (same launch, attach, profile lock,
   trusted click and "never reads cookies, storage or passwords" rules). The page is recognised by a
   provisional locator set (roles and accessible names, as the email-login driver reads claude.ai);
   any page outside it fails closed (`UnexpectedPage`, `NotSignedIn`, `ReauthRequired`,
   `ConsentRefused`), never guessed. The consent page may be served from either of the two
   **consent origins** the bundle names, the authorize URL's (`https://claude.com`) and
   `https://claude.ai`, which the authorize URL redirects to; a page on any other origin is
   `NotSignedIn`. On a consent origin, claude.ai's sign-in page (a path with a `login` segment, for
   example `/login?reauth=1&from=logout&returnTo=/oauth/authorize…`, "Log in — Continue with your
   Claude.ai account to authenticate connections", seen 2026-12-10) is `ReauthRequired`, whatever
   buttons it shows: claude.ai wants the account to sign in again, even when its home page looks
   signed in. Any other page showing the sign-in locators is `NotSignedIn`. The re-login below
   answers both; neither detail carries the page's query, which holds the address and the `state`.
   Tests point the endpoints at a simulated provider: `AH_CLAUDE_OAUTH_AUTHORIZE_URL` then makes its
   own origin the second consent origin too, unless `AH_CLAUDE_AI_ORIGIN` (`--claude-ai-origin`,
   loopback only, like the other overrides) names another, so a simulated authorize page is never
   paired with the live claude.ai.

   **The approval is a person's click.** claude.ai's consent page ("Claude Code would like to
   connect to your Claude chat account … Authorize · Decline · Logged in as <email>") answers
   Authorize by minting an attestation that carries an hCaptcha token before it calls its authorize
   endpoint, and hCaptcha withholds that token from automation (seen live on 2026-12-10: the button
   stays busy behind a hidden challenge frame). Agent Harbor does not work around it: no solver and
   no substituted attestation. So by default (`--consent-by person`) the driver recognises the
   consent page, tells the person which window to use and what to check ("Logged in as" the
   intended account), and waits for their click (`--consent-wait-minutes`, default 10) without
   clicking itself; the window must be visible (`--headless` is refused with it), and the loopback
   listener waits as long as the person may take. No click within the wait is `consent-not-given`.
   `ah credentials mint` also hands the person a sign-in page met before consent
   (`ReauthRequired`, `NotSignedIn`): they sign in in that window (the email link's "Sign in here
   instead"), the driver keeps watching it, reopens the authorize page if the sign-in lands on
   claude.ai's home (`/`, `/new`), and hands over the consent once it appears; each step has the
   full wait. A re-login's mint does not: it stops there so the re-login signs in by email itself.
   This click is the one interactive step of a login (CLD-AREQ6: "the interactive login happens once
   per account"); everything before it and after it stays automated. The person is told on stderr;
   routing the notice as a fleet-attention item is **open**. `--consent-by click` has the driver
   click with trusted input instead, for a provider page without an attestation: the simulated
   provider of the tests.

3. Accept exactly one request on the listener: the `/callback` path with the `state` generated in
   step 1 (RFC 6749 §10.12); anything else is refused and the run fails `UnexpectedRedirect`. The
   code never appears in a log, an error or a report.
4. Exchange the code over the back channel (never from the browser), with the endpoint fixed by
   the flag or environment (`AH_CLAUDE_OAUTH_TOKEN_URL`, default above; an override must be on a
   loopback address, because the held refresh sends the refresh token to the same host; redirects
   not followed), then fetch the profile the same way (`AH_CLAUDE_OAUTH_PROFILE_URL`).
5. **Account check.** When the registry account already exists, or `--expect-account-fingerprint`
   is given, the profile's account must be that account (compared by SHA-256 fingerprint of the
   account uuid); a mismatch is `WrongAccount` and nothing is stored. This stops a profile that is
   signed in to another account from replacing a login.
6. Assemble the payload exactly as Claude Code stores it: `claudeAiOauth` with `accessToken`,
   `refreshToken`, `expiresAt` (milliseconds), `scopes` (from the answer's `scope`),
   `subscriptionType`, `rateLimitTier`, and `refreshTokenExpiresAt` when the answer has
   `refresh_token_expires_in`.

**Target refused before the browser.** Before any browser starts, the mint refuses what custody
would refuse after consent for a reason the registry already shows, so no consent is spent on a
login that cannot be stored: this host is not a vault device (`no-vault-device`); the named account
is encrypted at rest; it is held by another device (`not-held`); or it holds a `claude
setup-token` (`setup-token-account`). A full login never replaces a setup token, which the remote
LLM proxy serves: it is minted under the parallel label `<label>-cloud` and linked to the
setup-token account by `cloud.accounts.<label>-cloud.limits-account = "claude:<label>"`
(decision D1 of `cloud-mgr`, 2026-12-10), and the refusal names that remedy. Custody checks each
again after consent.

**Custody.** The minted login is stored as a held login of this host: a `rotating-token` registry
entry with a holder record naming this vault device ([Remote-LLM-Proxy-Held-Logins.md § Holding a
login](Remote-LLM-Proxy-Held-Logins.md#holding-a-login)), sealed into the vault. Minting into an
account that already holds one is a re-authentication: under the account's credential-file lock, the
stored login is replaced (a new token family), the refresh journal is removed and the holder record's
`last_refresh_error` cleared, exactly as `ah credentials reauth`. Refresh uses the existing held-login
refresh with its single-flight, lock and write-ahead journal; no second refresher exists.

**Launch materialization (`ah_credentials::claude_full_login::materialize`).** A launch of
`claude --cloud`, `--teleport` or an `ah cloud` API call takes the login from custody, never from
`~/.claude`:

1. Under the held-login lock, refresh when the access token expires within the launch margin
   (default 30 minutes, at least 10), through the held refresh. Claude Code refreshes on its own
   when `expiresAt` is at most five minutes away, so the floor gives every launch at least five
   minutes before it would present the placeholder, and a token still within those five minutes
   after its refresh is refused. A launch is a short process (`claude --cloud`, `--teleport`, one
   `ah cloud` call); each launch materializes again, and a long-lived Claude Code process on a
   materialized login is not supported.
2. Write `<dir>/.credentials.json` (mode `0600`, directory `0700`) into the account's own
   `CLAUDE_CONFIG_DIR` with the current `accessToken` and `expiresAt`, the scopes and plan fields,
   and the placeholder refresh token `ah-vault-managed`; seed `hasCompletedOnboarding` in the
   directory's `.claude.json`. The child environment drops `ANTHROPIC_API_KEY`,
   `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`, `CLAUDE_CODE_OAUTH_REFRESH_TOKEN`,
   `CLAUDE_CODE_OAUTH_SCOPES`, `CLAUDE_CODE_OAUTH_CLIENT_ID`, `CLAUDE_CODE_CUSTOM_OAUTH_URL`,
   `CLAUDE_SECURESTORAGE_CONFIG_DIR` (another login store: an account mix-up) and
   `ANTHROPIC_BASE_URL` (another host would receive the full-scope access token). A
   `.credentials.json` already in the directory whose refresh token is not the placeholder is a
   second holder (someone ran `/login` there): the launch fails `foreign-login` before any
   refresh, and the file is left for the operator. On macOS Claude Code reads the Keychain before
   the file; materialization is specified for Linux launch hosts.
3. The Claude Code process therefore can never rotate the login: if it tries to refresh, the
   provider refuses the placeholder and only that process fails. What Claude Code does after that
   refusal (clear the file, prompt for `/login`) is unverified and is a step of the live run; the
   `foreign-login` check above catches a `/login` answered in the directory. The vault stays the single holder
   (Q10). Rejected: handing the CLI the real refresh token (the env route above or a copied
   `.credentials.json`), because the CLI's own refresh would rotate the token outside the lock and
   journal and leave two holders.

**Cloud materialization (`materialize_cloud_login`).** `ah cloud preflight` and `ah cloud launch`
materialize an account's held login into the account's config dir before they read it
([3rd-Party-Agents/Claude-Code-Web.md § Accounts and their
logins](3rd-Party-Agents/Claude-Code-Web.md#accounts-and-their-logins)): the Claude account of the
registry named by the cloud account's label, with the default launch margin. A setup-token account
is refused (`setup-token-account`); a label the registry does not name is left to the operator's
directory. The preflight's GitHub calls and Claude Code read the account from the directory's
`.claude.json`, and the held login records only fingerprints, so after materializing it seeds
`oauthAccount.accountUuid` and `oauthAccount.organizationUuid` from the profile endpoint (with the
materialized access token), keeping the file's other keys. The profile's account must be the one
the held login records (`wrong-account` otherwise, and nothing is written); a file already naming
that account and an organization is not fetched again.

**Re-login on expiry.** Everything but the consent click runs unattended: the click is a
person's, as in the mint (step 2). When the held refresh answers
`remote_proxy_held_credential_needs_login` (the provider refused the refresh token, or an
interrupted refresh could not be recovered) or reports refresh-token reuse, both permanent until
the login is replaced, `ah_credentials::claude_full_relogin::relogin` (`ah credentials relogin
<ACCOUNT>`, and `ah credentials materialize --relogin` for a launch,
[CLI/credentials.md](CLI/credentials.md)):

1. signs the account's managed browser profile in to claude.ai again through the email magic-link
   channel ([Email-Login-Link-Forwarding.md § Claude Email-Login Driver
   (CM5)](Email-Login-Link-Forwarding.md#claude-email-login-driver-cm5)), when the consent mint
   reports `NotSignedIn`, or with `force_sign_in` when it reports `ReauthRequired` (the authorize
   page sent a profile that looks signed in to `/login?reauth=1`). The channel is the account's
   sign-in mail read from Apple Mail on the browser host
   ([Email-Login-Link-Forwarding.md § Apple Mail read
   (CLD-M8)](Email-Login-Link-Forwarding.md#apple-mail-read-cld-m8)); a host without Mail.app uses
   the login mailbox or the IMAP read. No TOTP seed and no password is used (CLD-AREQ6);
2. runs the full-login consent mint in that profile, with the account check of step 5 enforced
   against the account the stored login records (the operator's `--expect-account-fingerprint`
   only when it records none, and refused when it names another account, before any browser
   starts). It mints first and signs in only when the mint reports `NotSignedIn`, so a profile
   whose claude.ai session is still alive costs no mail; when the email driver finds the profile
   already signed in but the authorize page still shows it signed out, the run stops
   (`still-signed-out`) rather than loop;
3. stores the result as a re-authentication (above).

**Re-login limits.** A re-login that keeps failing must not loop against claude.ai or the mail
channel. One re-login of an account runs at a time: it holds the account's re-login lock
(`.claude.relogin.lock` beside the credential file) for the whole sequence, and a launcher that
waited on it re-reads the recorded failure and only materializes when the other one replaced the
login, so two launchers never mint two token families. Each account's attempt record
(`.claude.relogin.json`, mode `0600`, counts and times only) keeps the consecutive failed
re-logins and the email sign-ins of the last 24 hours. After a failed attempt the next one waits
15 minutes, doubling per further failure up to 24 hours (`relogin-backoff`); at most three login
mails are requested per account in any 24 hours (`relogin-mail-cap`, counted before the request,
so a crash still counts). A refusal before the browser opens, and the cap itself, are not failed
attempts; a success clears the failures. `ah credentials relogin --reset-backoff` is the
operator's override of the wait, not of the cap; `materialize` has no such option.

The two browser steps run one at a time over the same managed profile, each taking and releasing
its profile lock: the CDP consent transport of the mint, and the headed email-login window. A
re-login runs only on the login's holder (`not-held` elsewhere). A launch without `--relogin`
never opens a browser: it fails with the refresh failure's code and names `ah credentials
relogin`. `materialize` refuses the default `~/.claude` (and `HOME` itself) as the target
directory (CLD-AREQ6).

A refusal of the host as an untrusted device (`untrusted_device`, `no_device_proof`) is not an
expired login and starts no re-login: the exchange, the profile and the held refresh report
`trusted-device-required` (held code `remote_proxy_held_credential_trusted_device_required`) and
the stored login is kept. Agent Harbor enrolls no trusted device ([Claude-Code-Web.md § Passkeys
and trusted devices](3rd-Party-Agents/Claude-Code-Web.md#passkeys-and-trusted-devices)).

A human check on the sign-in page pauses through the step-up pause of the email-login driver and
surfaces a fleet-attention item; apart from it, only the consent click asks a person (mint step 2). The run never prints the address,
the link, the code or a token.

**Verification.** `full_login_from_vault_runs_cloud_api` and
`expired_session_relogs_through_email_channel`
([2026-11-19-Cloud-Sessions.milestones.org](../milestones/2026-11-19-Cloud-Sessions.milestones.org)
CLD-M1) run hermetically against the mock provider (`ah-cred-test-server`: authorize page, token
endpoint, profile and `GET /v1/code/sessions` requiring a full-scope bearer), and live against
claude.ai as operator-observed steps.

### ChatGPT Sign-In: Codex, OpenCode and Amp Compared

Researched 2026-10-23 for the remote LLM proxy's OpenCode and Amp gaps
([Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md) G5, G6). Details and sources:
[OpenCode.md § Credentials](3rd-Party-Agents/OpenCode.md#credentials) (OpenCode 1.19.0) and
[Amp.md § Credentials](3rd-Party-Agents/Amp.md#credentials) (Amp 0.0.1792022479-ge66e24).

**What Agent Harbor does today for a ChatGPT login.** `ah credentials mint --provider codex`
runs `codex login` in an isolated `CODEX_HOME` and intercepts `BROWSER`
([`mint.rs`](../crates/ah-cli/src/credentials/mint.rs)): the authorization-code flow with PKCE
and Codex's loopback listener on port 1455. `ah_credentials::provider_login::CodexLoginAdapter`
drives the same flow page by page (identifier, password, consent, code exchange) for automated
logins. The CM3 consent mint skips `chatgpt`/`codex` pairs: `codex login` has no verified consent
contract. On the proxy host, `ah_credentials::held` refreshes a held Codex login at
`https://auth.openai.com/oauth/token` with `CODEX_CLIENT_ID`.

**OpenCode.** OpenCode's ChatGPT sign-in is a port of Codex's, not a different design:

| Aspect           | Codex CLI (`codex-rs/login`)                                                                 | OpenCode 1.19.0 (`plugin/openai/codex.ts`)                                       |
| ---------------- | -------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| Client id        | `app_EMoamEEZ73f0CkXaXp7hrann`                                                               | the same                                                                         |
| Browser flow     | PKCE, `http://localhost:1455/auth/callback`                                                  | the same                                                                         |
| Authorize extras | `id_token_add_organizations`, `codex_cli_simplified_flow`, `originator=codex_cli_rs`         | the same, `originator=opencode`                                                  |
| Scopes           | `openid profile email offline_access api.connectors.read api.connectors.invoke`              | `openid profile email offline_access`                                            |
| Device flow      | `codex login --device-auth`: `/api/accounts/deviceauth/usercode`, `…/token`, `/codex/device` | the same endpoints ("ChatGPT Pro/Plus (headless)")                               |
| Refresh          | `POST /oauth/token`, the refresh token rotates, reuse revokes the family                     | the same request; the answer's `refresh_token` replaces the stored one           |
| Account id       | `chatgpt_account_id` claim of the `id_token`                                                 | the same claim (then `organizations[0].id`), from the `id_token` or access token |
| Stored           | `auth.json` with `id_token`, `access_token`, `refresh_token`, `account_id`                   | `auth.json` `openai`: `refresh`, `access`, `expires`, `accountId`; no `id_token` |
| Model calls      | `chatgpt.com/backend-api/codex/responses`, `ChatGPT-Account-ID`                              | the same URL, `ChatGPT-Account-Id`                                               |

**Amp.** Nothing to compare: Amp's ChatGPT sign-in happens on Amp's servers
(`ampcode.com/settings/model-routing?add=chatgpt`). The CLI never holds an OpenAI token, and
Amp calls OpenAI from its own servers.

**Verdict: what adopting OpenCode's approach would change for Agent Harbor.**

1. **Token handling: nothing to adopt.** The client id, token endpoint and rotation are the ones
   `ah_credentials::held` already implements for Codex. An OpenCode ChatGPT login is a Codex
   ChatGPT login in another file layout, so the held-login machinery serves it as it is. Only the
   layout is new: an import that reads OpenCode's `openai` entry, and a placeholder written in
   that layout.
2. **Tokens are interchangeable, but rotation families are not shared.** Any ChatGPT login of this
   client can serve Codex and OpenCode sessions alike: same bearer, same backend URL, same account
   header. The proxy therefore presents one held login to both agents' capture sessions (decision
   Q39 in [Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md#decisions)). Each
   sign-in still starts its own rotation family. Importing an OpenCode login must retire
   OpenCode's local copy, exactly as importing a Codex `auth.json` must retire Codex's, because
   both refresh against the same reuse detection. Converting OpenCode to Codex needs the first
   holder refresh to obtain an `id_token`; Codex to OpenCode needs no network call.
3. **The device-code variant is worth adopting, for minting on the proxy host.** It is Codex's
   own `--device-auth`; OpenCode shows that it is the same three HTTP calls from any client. If
   Agent Harbor issues those calls itself (or runs `codex login --device-auth`), a login can be
   minted on the holder: no loopback port, no `BROWSER` interception, no PTY. The user confirms
   the code on any device with a browser. The login is born on the proxy host, so it never needs
   to be moved and retired. It does not remove the human consent step: the user still signs in
   to ChatGPT and confirms the code. Automating that confirmation in a signed-in profile (CM3)
   needs a contract that types the user code, which CM3 does not do today. Codex treats a `404`
   from `deviceauth/usercode` as "device code login is not enabled", so the browser flow stays
   the fallback. ☐ Proposed as `ah credentials mint --device-code`, the way a device without a
   browser mints its own credential in an existing account
   ([Vault-Account-Credentials-Operations.md § Q85](Vault-Account-Credentials-Operations.md#minting-a-credential-in-an-existing-account-q85)).

### Syncing Existing Browser Profiles and Batch Multi-Account Onboarding

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ9.

Power users frequently maintain many LLM accounts (for example, five or ten Claude Code and ChatGPT
/ Codex subscriptions) by dedicating a separate personal browser profile (`Default`, `Profile 1`,
`Profile 2`, … in Google Chrome, Brave, Edge, or Firefox) to each account. While `ah credentials
import <agent>` imports only the single active CLI credential in the user's default `$HOME`, Agent
Harbor provides a first-class multi-profile browser-to-vault pipeline
([Browser-Session-Migration.md](Browser-Session-Migration.md)):

1. **Rich Multi-Profile Discovery (`ah credentials scan --browsers`):**
   - Scans all installed Chromium-family, Firefox, and Safari browsers.
   - Resolves each profile's human-chosen display name and signed-in email (`Local State` →
     `profile.info_cache` and `Preferences` on Chromium; `profiles.ini` on Firefox), active AI
     provider sessions (`claude.ai`, `chatgpt.com`, `cursor.com`, `gemini.google.com`, `grok.com`),
     and **co-located web-mail sessions** (`mail.google.com`, `outlook.office.com`,
     `app.fastmail.com`, `mail.proton.me`, `mail.yahoo.com`, `mail.zoho.com`, `icloud.com`).
2. **Path 1 — Direct Browser Session Sync (`SessionBundle` → Vault):**
   - Each selected `(browser_profile, provider)` pair maps **1:1** to its own Credential Registry
     account (e.g., `claude-work-1`, `codex-work-1`) and its own dedicated AH Agent Browser Profile
     (`<AGENT_BROWSER_PROFILES_DIR>/<account>/`, recording `sourceBrowserProfile` provenance in
     `metadata.json`). Multiple profiles are never merged into a single `default` profile.
   - Agent Harbor unlocks the browser installation's OS keystore key **once** (e.g., a single
     `"Chrome Safe Storage"` Keychain lookup on macOS) and batch-decrypts cookies + `localStorage`
     across all selected profiles into portable `SessionBundle`s, sealing each into the vault.
     _As implemented (M20, confirmed by M21):_ the Safe Storage key is resolved once per process (tested for two profiles of one installation) and the cookies are sealed as
     the managed profile's `acct/<account>/browser-profile` object; see
     [Browser-Session-Migration.md](Browser-Session-Migration.md) Path B1.
3. **Path 2 — Batch Profile-Driven CLI Token Minting (`--mint-tokens`):**
   - A browser session warms web/chat automations immediately, whereas CLI coding agents (`claude`,
     `codex`) run best with a native CLI token (`LongLivedIssuedToken` or `RotatingToken`).
   - When `--mint-tokens` is enabled during browser import, Agent Harbor iterates over each imported
     profile that holds an active `claude.ai` or `chatgpt.com` session, runs `claude setup-token` or
     `codex login` in an isolated temporary `HOME` and managed PTY (intercepting the browser launch
     via `BROWSER` and always restoring terminal modes on exit so an aborted `claude setup-token`
     process never leaves the operator's terminal in CSI-u keyboard mode), and routes the OAuth
     authorize URL into that exact browser profile.
   - **Strict per-profile browser routing:** On macOS, `open -na "Google Chrome" --args
--profile-directory=<dir>` is ignored when Chrome is already running and opens the URL in the
     last-focused window, which would silently mint duplicate tokens from the wrong account. Agent
     Harbor therefore either drives the account's isolated AH Agent Browser Profile via `ah browser`
     or invokes the browser binary directly with `--profile-directory=<dir>`, automatically clicking
     the OAuth consent button (surfacing the window only if the provider requests step-up
     verification).
   - **Liveness and account-uniqueness verification:** Because `claude setup-token` issues an
     `sk-ant-oat01-…` token carrying only the `user:inference` scope (`/api/oauth/profile` rejects it
     with a scope error), Agent Harbor pairs the browser profile's `Local State`
     (`profile.info_cache`) email with a 1-token Haiku inference probe and records the returned
     `anthropic-organization-id` response header to confirm that each profile minted a working token
     before sealing it into the vault alongside the `SessionBundle`. An organization is not an
     account: the seats of one Team or Enterprise organization share its id, so the organization and
     the profile's email together tell one account from another.
   - **As implemented (M20 chunk 3).** `--mint-tokens` runs the
     [CDP-attached consent mint](#cdp-attached-consent-mint-cm3) once per newly imported
     `(profile, provider)` pair, strictly one after another, each in that pair's own managed Agent
     Browser Profile (one browser process per profile, ended before the next starts; no profile's
     cookies, tab or lock is ever shared). It covers `claude`. A `chatgpt`/`codex` pair is reported
     `skipped` (`codex login` has no verified consent contract yet; run `ah credentials mint
--provider codex`). The minted token becomes its own registry account `<slug>-token` (agent
     `claude`, `LongLivedIssuedToken`, `browser_profile` linking to the profile), so the imported
     `BrowserSession` account `<slug>` is never overwritten. Tokens are sealed in one vault unlock
     after the batch.
   - **Probe and duplicates.** Each token is probed before it is stored (see the probe above). If
     two pairs of the same provider in one run report the same organization and their profiles
     carry the same signed-in email, the later one is `duplicate-org`: its token is discarded, not
     stored, and the outcome names the first account (`duplicateOf`). Two profiles signed into the
     same account therefore yield one token account, not two, while two seats of one organization
     yield two. A pair whose profile has no signed-in email is never discarded as a duplicate. A pair whose consent page is in an unexpected state, whose profile is not
     signed in, or whose probe fails is `failed` with the CM3 error and its manual fallback; the
     other pairs still run.
   - **Terminal state.** The CDP path starts no interactive CLI and allocates no PTY, and the
     browser's standard streams are null, so no terminal mode (including CSI-u keyboard mode) can be
     left changed. The `claude setup-token` PTY path of CM1 keeps its own handling.
4. **Path 3 — Batch Hard-Credential Enrollment (`--setup-email-forwarding`):**
   - When a profile also holds an active web-mail session for that account, Agent Harbor can chain
     directly into automated email magic-link forwarding setup across all selected profiles (see
     below and [Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md)).
5. **One-Command Incremental Re-Sync (`ah credentials import --from-browser --refresh`):**
   - For operators using the `LoginAutonomy::HumanAlways` posture (soft credentials only), running
     `ah credentials import --from-browser --refresh` re-reads the linked `sourceBrowserProfile` for
     every browser-backed account, refreshes the sealed `SessionBundle`s (and optionally re-mints
     expiring CLI tokens), and pushes the updated soft credentials to the fleet.

### Browser Scan (`ah credentials scan --browsers`)

Serves: CRED-AREQ9.

The scan is the read-only discovery step that precedes any import. It tells the developer which of
their personal browser profiles hold which provider sessions, so they can choose what to import. It
reads metadata only, and it is safe to run while the browsers are open.

**What the scan never does.** These are guarantees, each covered by a test:

- It never opens a browser's saved-password or key store: Chromium `Login Data` /
  `Login Data For Account`, Firefox `logins.json`, `key4.db` and `signons.sqlite`. Agent Harbor
  never reads saved passwords and never exports existing passkeys, in the scan or in any later
  import step.
- It never reads a cookie value. The cookie queries select only the host, the name and the expiry
  columns (`host_key`, `name`, `expires_utc` on Chromium; `host`, `name`, `expiry` on Firefox), so no
  `value` or `encrypted_value` byte leaves SQLite. Consequently it never decrypts a cookie and never
  asks the OS keystore for the browser's key (no Keychain prompt on macOS, no Secret Service or
  KWallet lookup on Linux, no DPAPI call on Windows). Unlocking the keystore is the import step's
  job ([Browser-Session-Migration.md § Collector B](Browser-Session-Migration.md#collector-b--personal-browser-profiles-single-or-batch-import)).
- It never creates, deletes or rewrites a file in a browser directory. Cookie stores are opened
  read-only through the untrusted-database hardening (`ah-foreign-sqlite`). The only shared state
  it touches is SQLite's own reader protocol: while a browser is running with a WAL-mode store, the
  read-only connection takes its read lock in that browser's existing `-shm` index, as every reader
  of the database does.
- It does not read Firefox `signedInUser.json`, which holds Firefox Account session tokens.

A cookie store is first opened as a consistent read-only connection. When a running browser's lock
prevents that (Chromium keeps its cookie database in exclusive locking mode), the main database
file is read as an `immutable=1` snapshot instead, which takes no lock and ignores the `-wal` file,
so a session established moments ago may not show until the browser checkpoints it. A WAL-mode
store whose `-wal` or `-shm` file is absent (Firefox's `cookies.sqlite` once Firefox has closed) is
read as an `immutable=1` snapshot from the start, because a read-only connection would create the
missing files (<https://www.sqlite.org/wal.html#readonly>); with no `-wal` file there is nothing
newer than the main file to miss.

**Where it looks.** The scan resolves each browser's user-data directory from the per-OS location
conventions below. `--browser-home <DIR>` (or the `AH_PERSONAL_BROWSER_HOME` environment variable;
the flag wins) replaces the user's home directory for this resolution: every location is then taken
relative to `<DIR>` (`<DIR>/.config`, `<DIR>/Library/Application Support`, `<DIR>/AppData/Local`,
`<DIR>/AppData/Roaming`), and `XDG_CONFIG_HOME`, `LOCALAPPDATA` and `APPDATA` are ignored. Tests
use it to scan fixture trees; operators can use it to scan a copied or mounted home.

| Browser (`id`)          | Linux (`$XDG_CONFIG_HOME` defaults to `~/.config`)                                                                | macOS (`~/Library/Application Support/…`) | Windows                                                |
| ----------------------- | ----------------------------------------------------------------------------------------------------------------- | ----------------------------------------- | ------------------------------------------------------ |
| Chrome (`chrome`)       | `$XDG_CONFIG_HOME/google-chrome`, `~/.var/app/com.google.Chrome/config/google-chrome`                             | `Google/Chrome`                           | `%LOCALAPPDATA%\Google\Chrome\User Data`               |
| Chromium (`chromium`)   | `$XDG_CONFIG_HOME/chromium`, `~/snap/chromium/common/chromium`                                                    | `Chromium`                                | `%LOCALAPPDATA%\Chromium\User Data`                    |
| Edge (`edge`)           | `$XDG_CONFIG_HOME/microsoft-edge`                                                                                 | `Microsoft Edge`                          | `%LOCALAPPDATA%\Microsoft\Edge\User Data`              |
| Brave (`brave`)         | `$XDG_CONFIG_HOME/BraveSoftware/Brave-Browser`                                                                    | `BraveSoftware/Brave-Browser`             | `%LOCALAPPDATA%\BraveSoftware\Brave-Browser\User Data` |
| Arc (`arc`)             | —                                                                                                                 | `Arc/User Data`                           | —                                                      |
| Opera (`opera`)         | `$XDG_CONFIG_HOME/opera`                                                                                          | `com.operasoftware.Opera`                 | `%APPDATA%\Opera Software\Opera Stable`                |
| Vivaldi (`vivaldi`)     | `$XDG_CONFIG_HOME/vivaldi`                                                                                        | `Vivaldi`                                 | `%LOCALAPPDATA%\Vivaldi\User Data`                     |
| Firefox (`firefox`)     | `~/.mozilla/firefox`, `~/snap/firefox/common/.mozilla/firefox`, `~/.var/app/org.mozilla.firefox/.mozilla/firefox` | `Firefox`                                 | `%APPDATA%\Mozilla\Firefox`                            |
| LibreWolf (`librewolf`) | `~/.librewolf`                                                                                                    | `librewolf`                               | `%APPDATA%\librewolf`                                  |

A browser is reported when its directory exists and holds at least one profile with a cookie store
(Chromium `Network/Cookies` or legacy `Cookies`; Firefox `cookies.sqlite`). Safari is not scanned
yet: its `Cookies.binarycookies` store needs Full Disk Access and a separate parser (Planned).

**Profile identity.**

- _Chromium family:_ the profile directories are `Default` and `Profile N`. The display name and
  signed-in email come from `Local State` → `profile.info_cache.<dir>` (`name`, `user_name`), falling
  back to the profile's `Preferences` → `profile.name` and the first `account_info[].email`. Every
  distinct `account_info[].email` is reported as an account email. `Default` is the default profile.
- _Firefox family:_ profiles come from `profiles.ini` sections `[ProfileN]` (`Name`, `Path`,
  `IsRelative`, `Default`). The default profile is the one an `[Install…]` section names with
  `Default=<path>` (Firefox 67+), or, when no such section exists, the one marked `Default=1`. A profile whose path resolves outside the browser directory is ignored. The display
  name is `Name`. The signed-in Firefox Account email is the `services.sync.username` preference in
  the profile's `prefs.js` when present.

A missing, unreadable, oversized (over 32 MiB) or malformed `Local State`, `Preferences`,
`profiles.ini`, `prefs.js` or cookie store never aborts the scan: the affected field is left empty
and a human-readable note is added to that profile's (or browser's) `issues`.

**Session detection.** For each profile the scan reads the cookie metadata and matches it against
the service signatures below. A cookie matches a service when its host equals one of the service's
domains or is a subdomain of one, and its name is one of the service's session-cookie names (a
trailing `*` is a prefix match). A service is reported when at least _min_ distinct matching names
are present. Its `state` is `active` when at least _min_ of those cookies are unexpired (a cookie
without an expiry is a browser-session cookie and counts as unexpired) and `expired` otherwise.
Services whose session-cookie names are not known match any cookie on their mail host and report
`confidence: host-cookies` instead of `session-cookie`; such a row is a hint, not proof of a login.

| Service (`id`) | Category    | Domains                                                                             | Session-cookie names (_min_)                                                       |
| -------------- | ----------- | ----------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| `claude`       | ai-provider | `claude.ai`, `claude.com`                                                           | `sessionKey` (1)                                                                   |
| `chatgpt`      | ai-provider | `chatgpt.com`, `openai.com`                                                         | `__Secure-next-auth.session-token`, `…session-token.0`, `….1` (1)                  |
| `cursor`       | ai-provider | `cursor.com`                                                                        | `WorkosCursorSessionToken` (1)                                                     |
| `gemini`       | ai-provider | `google.com`                                                                        | `SID`, `__Secure-1PSID`, `__Secure-3PSID`, `HSID`, `SSID`, `APISID`, `SAPISID` (2) |
| `grok`         | ai-provider | `grok.com`, `x.com`                                                                 | `sso`, `sso-rw`, `auth_token` (1)                                                  |
| `gmail`        | webmail     | `mail.google.com`                                                                   | `OSID`, `__Secure-OSID` (1)                                                        |
| `outlook`      | webmail     | `outlook.office.com`, `outlook.office365.com`, `outlook.live.com`, `login.live.com` | `DefaultAnchorMailbox`, `MSPAuth`, `MSPProf`, `WLSSC`, `__Host-MSAAUTH` (2)        |
| `yahoo`        | webmail     | `yahoo.com`                                                                         | `T`, `Y`, `A3` (2)                                                                 |
| `proton`       | webmail     | `proton.me`                                                                         | `AUTH-*` (1)                                                                       |
| `icloud`       | webmail     | `icloud.com`                                                                        | `X-APPLE-WEBAUTH-TOKEN`, `X-APPLE-WEBAUTH-USER` (1)                                |
| `fastmail`     | webmail     | `app.fastmail.com`                                                                  | any cookie (host-cookies)                                                          |
| `zoho`         | webmail     | `mail.zoho.com`, `mail.zoho.eu`                                                     | any cookie (host-cookies)                                                          |

Each detected service also carries the session's migratability as the
[`SessionBundle`](Browser-Session-Migration.md) migration policy classifies the matched hosts and
cookie names (`detect_migratability` with the default `DeviceBoundPolicy`): Google-hosted sessions
(`gemini`, `gmail`) are `device-bound`, the others `migratable` unless a cookie name carries a
DBSC/device-bound marker. Cookie _names_ are reported; cookie values never are.

The output format (human table and the `ah-browser-scan/v1` JSON document) is specified in
[CLI/credentials.md § ah credentials scan](CLI/credentials.md#ah-credentials-scan).

## Registry ⇄ Vault Bridge and Cross-Executor Sync

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ6, CRED-AREQ7.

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

### Deleting an account across devices

Removing an account on one device must remove it on the others, and no device
may bring it back. A removal that only deleted the local registry entry would
leave the sealed object in the vault and on the relay, and the next pull on any
device (or the same one) would write the account back. So `ah credentials remove
<ACCOUNT>` of an account this vault has sealed replaces the account's object
(`object_id(account, agent)`) with a **deletion tombstone**:

- **Format.** The same `ah-registry-credential/v1` envelope as a credential,
  with `tombstone: true`, `credential: null`, no `holder`, the account metadata
  (name, agent, aliases, kind; no secret) and `deleted_at` (RFC 3339, the
  removal time on the removing device); `last_refresh` is `deleted_at`. It is
  sealed under the UMK like any object, so the relay sees ciphertext and cannot
  tell a tombstone from a credential. A holder tombstone
  ([Remote-LLM-Proxy.md](Remote-LLM-Proxy.md)) is a different tombstone (it has a
  `holder`, no `deleted_at`), and a removal never overwrites one: custody
  outranks a removal.
- **Which removals get one.** Only an account the vault already sealed (an object
  under its id, or one the sync ledger knows). An account the sync policy never
  sealed (a rotating login not opted in, a refused device-bound session) has
  nothing to propagate: `remove` reports `not-synced` and seals nothing. A
  skipped or refused credential in a push or pull report never becomes a
  tombstone, a removal, or a deletion. The report of `remove` (`--json`
  `vault_removal`) is `tombstoned`, `not-synced`, `pending` or `holder-kept`.
- **A locked vault.** If the vault cannot be unlocked without a prompt, the
  removal is written to `pending-removals.json` in the credentials directory
  (registry metadata and the removal time, no credential) and sealed by the next
  unlocked `push`, `sync` or background pass. A name re-added in the meantime
  drops the pending entry: the `mint`, `add` or `import` that stores the name
  under the same agent removes its entry from `pending-removals.json` as it
  stores the account, whether or not the vault is unlocked, so no later pass can
  seal a tombstone over the re-added account (an unlocked pass also skips an
  entry whose account was created after the removal).
- **Applying one.** A pull (and the daemon's background pass) that installs a
  deletion tombstone removes the local registry entry and its key files and
  reports the credential `removed`. The local entry is kept instead when it is
  held by the LLM proxy or retired (custody), or was **created after** the
  removal (`created > deleted_at`: the operator re-added the name here), which
  is reported `kept-local`. No local entry is already the outcome (`unchanged`).
- **Conflicts.** `ah-vault-sync-client`'s resolver lets a deletion tombstone win
  against any copy of the account created before `deleted_at`, however fresh
  that copy's refresh; a copy created after it wins. A stale device that pushes
  a copy it never saw removed therefore receives the tombstone.
- **The push reconcile.** `push` never seals a registry entry over a deletion
  tombstone when the entry was created before the removal (a restored backup, a
  device that has not pulled): it is skipped with "removed on another device"
  and a `pull` retires it. Re-adding the name (`mint`, `add`, `import`) creates
  a new account whose seal supersedes the tombstone at the next version.
- **Clocks.** `deleted_at` is the removing device's clock and `account.created` is
  the clock of the device that created the account; the rules above compare the
  two. A device whose clock is wrong by more than the age of the account (or by
  more than the time between a removal and a re-add) can therefore make a
  removal lose against a stale copy, or a re-created account lose against the
  tombstone. Both are recoverable by hand (`remove` again, or re-add the name)
  and neither exposes a credential; a logical clock per account is the follow-up
  that removes the dependency.
- **Retention.** A tombstone is kept for as long as its object is: nothing
  expires it automatically. A device offline for longer than any expiry would
  otherwise resurrect the account, and a tombstone is a few hundred bytes.
  Re-adding the name replaces it; there is no garbage collection yet (tracked as
  a follow-up with a per-device acknowledgement).

### Sync Policy by Credential Tier

| Credential / Factor Kind                               | Tier      | Default Sync Behavior                    | Rationale & Invariants                                                                                                                                                                                                                                                |
| ------------------------------------------------------ | --------- | ---------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `LongLivedIssuedToken`, `StaticKey`                    | Soft      | **Synced by default**                    | Stateless across machines; gives every executor immediate warm CLI launch with no refresh-token rotation conflict.                                                                                                                                                    |
| `BrowserSession` (`SessionBundle`, `Migratable`)       | Soft      | **Synced by default**                    | Portable cookies + `localStorage` + `IndexedDB` + `Fingerprint` ([Browser-Session-Migration.md](Browser-Session-Migration.md)); warms target browser profiles so web/chat sessions start without a login ceremony.                                                    |
| `RotatingToken` (Codex `auth.json`, Claude/Grok OAuth) | Soft      | **Handover only** (`--include-rotating`) | Never sealed for every device, whether imported, minted or added (Q59, below). `push --include-rotating` hands one over to the LLM proxy host and refuses it without one (Q50). `mint`, `add` and `import` print `rotating_credential_warning` (single-executor use). |
| `Totp`, `SoftTokenCredential`, `InboundAddress`        | Soft/Hard | **Synced by default (when enrolled)**    | Hard renewal factors (`SecretTier::TwoFactor`) enabling any authorized executor to re-authenticate and mint a fresh soft credential unattended when the active soft credential expires.                                                                               |
| `BrowserSession` (`SessionBundle`, `DeviceBound`)      | Soft      | **Structurally excluded (refused)**      | Bound to the source device's TPM (DBSC, e.g., Google/Gemini); cannot authenticate on another host and is refused with a recorded `DroppedItem`.                                                                                                                       |
| `BrowserSession` (`SessionBundle`, `Unknown`)          | Soft      | **Structurally excluded (refused)**      | Nothing shows the session is portable (no session cookie was captured); refused on `push` and `pull` with a recorded `DroppedItem`, like `DeviceBound`.                                                                                                               |

**Enforcement and reporting (M21, ✓).** The table is enforced in code
([`sync_policy.rs`](../crates/ah-cli/src/credentials/sync_policy.rs),
[`vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs)), not left to the caller:

- **Device-bound sessions are refused structurally, on both sides.** A managed browser profile
  (the `acct/<name>/browser-profile` object that `import --from-browser` seals, or any profile an
  operator or agent built) whose cookies fall under the device-bound rule — the same rule the
  scan, the import planner and `plan_migration` apply (`detect_migratability` with the default
  `DeviceBoundPolicy`: Google hosts and `login.microsoftonline.com` are DBSC default-on, and any
  cookie carrying a DBSC / device-bound marker) — is **not sealed** by `push` and is **not
  materialized** by `pull`, whatever objects a relay or an older device delivers. No flag lifts
  it (`--include-rotating` does not). The jar is refused as a whole, because a bound session
  cannot authenticate on another host and shipping the rest of it would make the target browser
  fail in confusing ways instead of asking for a sign-in. Consequence: a profile signed in to a provider through Google or Microsoft
  single sign-on holds device-bound cookies and does not sync at all; dropping only those cookies
  would leave a session the provider rejects, and `plan_migration` already refuses a bound bundle
  whole. The operator is told so (the message names the first bound cookie and the remedy: sign in
  on the target, or use a provider-issued token from `ah credentials mint`). A registry login of kind
  `browser-session` whose payload carries a device-bound cookie jar is refused the same way. The
  refusal records the dropped items (`kind`, cookie name or origin, reason; never a value; at most
  20, then a summary item) and is reported as `refused`, not `skipped`: it is the policy working,
  so it does not make `push` exit non-zero.
- **Rotating tokens** are never sealed for every device (Q59, below); every skip and refusal
  names its reason, and `mint`, `add` and `import` print the concurrent-use warning.
- **Enrolled hard factors sync by default** (`ah credentials 2fa add-totp|add-passkey`): each
  factor of an account is sealed as its own `ah-factor-credential/v1` object
  `acct/<account>/2fa-<label>` carrying the factor's metadata and its decrypted secret (a TOTP
  seed or the soft-passkey private key) under the UMK, and `pull` re-encrypts it into the target's
  factor store (`keys/<account>/two-factor/`) under the target's passphrase. The factor store is
  encrypted under the passphrase itself, so an OS-keystore unlock cannot read it: without a
  passphrase the factors are reported `skipped` with that reason. A `local_only` factor (the
  IMAP-read app password) is never exported. A pulled factor replaces a local one of the same
  label only when it was enrolled later; a local `local_only` factor is never replaced. Every
  decryption on the push side emits the mandatory `two_factor_secret_decrypted` audit event
  (target `ah_audit`).
- **One outcome per credential.** A `push` / `pull` pass reports, for every credential it
  looked at, its tier (`long-lived-issued-token`, `rotating-token`, `browser-session`,
  `hard-factor:<kind>`, `static-key`, ...), what happened (`synced`, `unchanged`, `materialized`,
  `kept-local`, `removed`, `skipped`, `refused`) and why, plus the dropped items of a refusal — see
  [CLI/credentials.md](CLI/credentials.md#ah-credentials-sync--push--pull).
- **Browser sessions travel inside the managed-profile object.** The dedicated
  `acct/<account>/<provider>:browser-session` `SessionBundle` object that earlier drafts named is
  **not** produced: the managed-profile object already carries the decrypted session cookies, is
  already reconciled by `push` / `pull` and gives the target an Agent Browser Profile it can launch
  with. `localStorage` / fingerprint capture, if it lands, extends that object's envelope
  (`ah-browser-profile-session/v1`) rather than adding a second object per pair.

**Held logins (✓).** A rotating login that a remote LLM proxy host holds
(taken into custody by `add`/`import` on the proxy's credential store, or handed over by `push`
and taken by `pull` there) is never synced: `push` skips it with or without `--include-rotating`
and refuses an account the server's proxy registration lists in `held_accounts` (matched within
the proxy's own vault only); its vault object
is a holder tombstone (envelope metadata and holder record, no credential); `pull` never
materializes it and retires local copies when it sees the tombstone. Moving a login from a device
to the proxy host (`push`, when the server's proxy registration names a proxy store of the same
vault) uses a **handover object** sealed to the proxy host's device key
(`ah_vault_crypto::wrap::wrap_to_recipient`) around an object sealed under the UMK, so only that
device can open it and only a device of the vault can write it
([Remote-LLM-Proxy-Held-Login-Custody.md § Sync of held logins](Remote-LLM-Proxy-Held-Login-Custody.md#sync-of-held-logins)).

**Importing a rotating login (✓).** `ah credentials import <agent>` copies an agent's own
interactive login into Agent Harbor. That act does not say "fan this token out to every
executor", so an import is never an implicit opt-in:

- When the imported payload carries a non-empty refresh token anywhere in it
  (`CredentialKind::classify_deep`, which also sees nested tokens such as Grok's
  `<issuer>::<client>.refresh_token` and Codex's `tokens.refresh_token`) **and the provider
  rotates refresh tokens**, the account is recorded with `credential_kind = rotating-token`.
  The provider decides, not the presence of the token: one table
  (`RefreshTokenSemantics::of`, see
  [Credential-Automation.md](Credential-Automation.md#credential-kinds-and-multi-executor-sync-strategy))
  lists Google (agy/Antigravity, Gemini CLI) as reusable and every other provider, including
  Codex, Claude Code's interactive login and `grok login`, as rotating. A payload whose top
  level carries session cookies is recorded as `browser-session` and is treated the same way.
- A Google login (agy's `token.refresh_token`, Gemini's `oauth_creds.json.refresh_token`) is
  not rotating: Google refresh tokens are not replaced on refresh and stay valid until revoked
  or unused for six months
  ([Google: Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)).
  It keeps an unrecorded kind like any other shareable import, is sealed at import on a
  vault-enrolled device without the rotating warning, and a plain `push` uploads it. An
  account recorded `rotating-token` by an earlier release keeps that kind until it is removed
  and imported again.
- Such an account is **not sealed into the vault at import**, even on a vault-enrolled
  device. The import prints `rotating_credential_warning` and a note that the account stays
  on this device unless `ah credentials push --include-rotating` hands it over to the LLM
  proxy host of the vault.
- `push` (and `sync --push`) without `--include-rotating` skips it with "rotating login
  kept on this device". With
  `--include-rotating` it is handed over to the LLM proxy host when the server's proxy
  registration names one of this vault and the proxy can hold it; otherwise it is refused
  (`refused`, `rotating_login_has_no_custodian`): nothing is sealed or uploaded, because a
  rotating login sealed under the UMK reaches every device of the vault, and two holders of
  one refresh token invalidate each other
  ([Remote-LLM-Proxy-Held-Login-Custody.md § Sync of held logins](Remote-LLM-Proxy-Held-Login-Custody.md#sync-of-held-logins),
  Q50). Before Q50 it was sealed and uploaded with the warning.
- Other imported payloads keep an unrecorded kind and are sealed at import as before.

**Minting or adding a rotating login (✓).** `mint` and `add` acquire a credential for Agent
Harbor. A minted long-lived token (Claude `setup-token`, `long-lived-issued-token`) and every
other shareable login are sealed at once on a vault-enrolled device and synced by default. A
rotating credential produced by `mint` (for example `codex login`) or by `add` is **never
sealed for every device**, on any store (decision Q59 of
[Remote-LLM-Proxy.md](Remote-LLM-Proxy.md#decisions)): it stays on the device that signed in,
exactly like an import, because every object sealed under the UMK can be opened by every
device of the vault, and two holders of one rotating refresh token invalidate each other.

- `add` classifies the acquired payload exactly as `import` does (`classify_deep`) and records
  `credential_kind = rotating-token` (or `browser-session`); other payloads keep an
  unrecorded kind.
- `mint` and `add` print a note that the login is stored on this device only, and
  `rotating_credential_warning`; `add --json` reports `vault_object: null` for it.
- `push` skips it ("kept on this device"); `--include-rotating` hands it over to the LLM
  proxy host of the vault, its single custodian, and refuses it without one (Q50). On the
  proxy's own credential store `add` and `mint` take custody instead, as `import` does
  ([Remote-LLM-Proxy-Held-Login-Custody.md](Remote-LLM-Proxy-Held-Login-Custody.md)).
- `ah credentials share` refuses it (`single_holder_login_not_distributed`, Remote-LLM-Proxy
  Q61): every member of the team would hold the refresh token.
- A device that needs a rotating login signs in there itself (its own lineage, the
  per-executor rule of [Credential-Automation.md](Credential-Automation.md)).
- Copies sealed for every device before Q59 (by `add`, `mint` or an older release) are
  inert (Q60): no `push` uploads them again (they are reported under `withheld`), no `pull`
  materializes them (`refused`, `single_holder_login_not_distributed`), and a plain `push`
  from the device that has the login hands it over when there is a custodian.

Before Q59, `add` and `mint` sealed a rotating login at once on a vault-enrolled device, so
the next plain `push` gave every device a copy (gap G15 of
[Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md)).

### Open-Server Blind Relay

Both the hosted platform and the open self-hosted `ah-rest-server` expose the zero-knowledge object
relay endpoints consumed by `ah-vault-sync-client`:

- `PUT /api/v1/vault/objects/{id}` — stores or replaces an owner-scoped opaque ciphertext object,
  enforcing a monotonically increasing `version` (starting at `1`) and optional `baseVersion`
  compare-and-set. Concurrent PUTs of one object are serialized: the version check and the
  replacement are one step, so of several PUTs establishing the same version exactly one succeeds
  and the others get `409 Conflict`. A concurrent PUT is never answered `500`, and a concurrent
  GET sees the previous object or the new one, never a partial or missing one.
- `GET /api/v1/vault/objects/{id}` — returns `{objectId, version, ciphertext}` for the
  authenticated owner.
- `GET /api/v1/vault/objects` — lists `{objectId, version}` summaries for the authenticated owner.

The server stores and returns hex ciphertext verbatim without ever holding the unseal keys. Clients
authenticate via an `ah login` session JWT (OAuth device grant or API-key session exchange) or a
configured `[servers.<name>]` API key ([Self-Hosted-Fleet.md](Self-Hosted-Fleet.md)).

#### The owner of a relay request

The open server's relay keeps one store per owner, for the objects above and for the device
enrollment entries (`/api/v1/vault/enrollments`,
[Self-Hosted-Fleet.md § 3.6.1](Self-Hosted-Fleet.md)). Every route reads, lists, writes and
deletes only in the caller's own store:

| Server       | The owner of a request                                                                                                        | Who else reaches it |
| ------------ | ----------------------------------------------------------------------------------------------------------------------------- | ------------------- |
| Single-user  | the server's one user (the default organization), whatever `X-User-Id` or API key the request carries                         | nobody else exists  |
| Multi-tenant | the caller's account in the caller's organization: the authenticated user id and the organization of the request's credential | nobody              |

- On a multi-tenant server the owner is a person, as for the hosted vault's objects and devices
  ([Platform-Login-and-Credential-Sync.md § Hosted vault storage](Platform-Login-and-Credential-Sync.md#hosted-vault-storage)).
  The organization's owners and operators, members of the caller's teams and members of
  other organizations hold stores of their own and reach no other one.
- An id held in another owner's store answers `404`, the same answer as an id that does not
  exist. A write of that id creates or replaces the caller's own object, which is a separate
  object and starts at version `1`; a delete removes the caller's own entry only. Lists hold
  the caller's own objects and enrollment requests only, and the cap of held enrollment
  requests (granted ones included) counts each owner's requests apart.
- A multi-tenant request with no authenticated user id is refused with `401`. Agent SDK tokens,
  Manager tokens and session capability tokens reach none of these routes.
- A multi-tenant server serves no object or enrollment entry kept for the organization as
  a whole. Such files, written before the relay kept a store per owner, stay on disk and are
  never read; each device uploads its objects again on its next push.
- A team-shared object travels through the same routes as a personal one, so on a
  multi-tenant server it reaches the devices of the account that uploaded it. The open server
  keeps no team store; the hosted platform's team objects are described in
  [Platform-Login-and-Credential-Sync.md § Hosted vault storage](Platform-Login-and-Credential-Sync.md#hosted-vault-storage).

### End-to-End Verification with `ah ask` (Workstation Vault → Self-Hosted OSS Server & Cached-Soft CI)

`ah ask` is the primary end-to-end verification probe proving that captured and synchronized
credentials work for real agent and browser-chat sessions:

1. **Local workstation capture & warm-start verification:**
   - After importing personal browser profiles (`ah credentials import --from-browser
--all-profiles --mint-tokens`) or minting tokens into the workstation's local vault, the
     operator (or interactive milestone verification) runs: - `ah ask --only-agents --include <claude|codex|gemini|cursor> "<prompt>"` with the target
     account to verify that the materialized CLI token launches the agent and returns a valid
     answer. - `ah ask --service <chatgpt|claude|gemini|grok> --browser-profile <account-slug> "<prompt>"`
     to verify that the imported `SessionBundle` seeded into
     `<AGENT_BROWSER_PROFILES_DIR>/<account-slug>/` opens an already-authenticated web chat
     session and returns a response without a login ceremony.
2. **Cross-host synchronization to a self-hosted OSS server (`[servers.<name>]`):**
   - The workstation pushes sealed vault objects to the self-hosted `ah-rest-server` via
     `ah credentials push --server <name> [--include-rotating]`, and the server (or an enrolled
     fleet executor) pulls and materializes them via `ah credentials pull --server <name>` (or
     daemon background sync).
   - Running the same `ah ask` agent and `--service … --browser-profile …` queries on the
     self-hosted server verifies that both CLI tokens and portable `SessionBundle`s survive
     cross-host vault transfer and authenticate immediately on the remote Linux host.
3. **Cached soft-credential CI gate (Tier 2a):**
   - In CI (`M15`, `crates/ah-cred-test-server/test-accounts.toml`), cached soft credentials
     (`soft_secret_refs`: `LongLivedIssuedToken`, `StaticKey`, opt-in `RotatingToken` (minted on the target only), and
     `*-browser-session` `SessionBundle`s) are decoupled from `hard_secret_refs` (`*-password`, `*-totp-seed`,
     soft-passkeys, email magic-link channels).
   - A rotating lineage (`*-consumer-lineage`) is never propagated (Q59): the gate asserts
     that no object of it reaches the relay and mints it on the target executor, its single
     holder, with `ah credentials mint --from-stdin`.
   - The Tier-2a CI gate (`e2e_live_cached_soft_credentials_propagate_and_serve_ah_ask`) seals
     cached soft credentials on a source host/vault, pushes and pulls them through the blind relay to
     a target executor environment with no hard credentials mounted, and verifies live execution via
     `ah ask` / authenticated probes. This continuously tests soft-credential consumption and
     cross-host propagation while minimizing hard-credential exposure and full-login rate-limit
     pressure. It drives the real `ah credentials push` / `pull` against an in-process OSS
     `ah-rest-server` blind relay, so the relay only ever holds opaque ciphertext (CM4). The test
     asserts that no stored relay object contains any credential value.
   - Its hermetic counterpart
     (`e2e_hermetic_cached_soft_credentials_propagate_without_login_ceremony`, run on every PR)
     drives the same pipeline over invented soft credentials accepted by `ah-cred-test-server`.
     Both tests live in
     [`e2e_live_soft_credentials_m15.rs`](../crates/ah-cli/tests/e2e_live_soft_credentials_m15.rs);
     [Credential-Automation.md](Credential-Automation.md) §Testing Strategy (Tier 2a) has the gate
     and probe contract.

## Hard Credential: Claude Magic-Link Email Channel

Serves: CRED-AREQ4, CRED-AREQ9.

When a developer opts into unattended renewal (`LoginAutonomy::StoredFactors` / `PlusEmail`) for an
Anthropic account, the hard credential is the **email magic-link channel**
(`email_link::InboundAddress`): when the ~1-year `setup-token` or browser session expires, Agent
Harbor drives the Claude login and consumes the magic-link or one-time code delivered to that
channel ([Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md)). The driver that does
this, signing the account's Agent Browser Profile in to claude.ai through the login mailbox or the
IMAP-read inbox (`ah credentials email-forwarding login`, and the login-acquisition orchestrator's
unattended email step), is specified in
[Email-Login-Link-Forwarding.md § Claude Email-Login Driver (CM5)](Email-Login-Link-Forwarding.md#claude-email-login-driver-cm5)
(◐ hermetic, 2026-10-22; the run against claude.ai is pending).

### Least-Privilege Mail Ingress and Two-Tier Automated Setup

Whole-mailbox grants (IMAP credentials or `gmail.readonly`) expose all of the developer's mail and
are **not** least-privilege. The primary design is a **sender-scoped forwarding filter**
(`from:mail.anthropic.com → {slug}.login-<token>@mail.agent-harbor.com`) so only provider login mail
ever leaves the mailbox.

To eliminate repetitive manual filter setup across many accounts and email providers, Agent Harbor
automates the forwarding configuration using two complementary tiers (specified in detail in
[Email-Login-Link-Forwarding.md § Automated Forwarding Setup Across Email Providers](Email-Login-Link-Forwarding.md#automated-forwarding-setup-across-email-providers)):

1. **Self-completing target verification (`ForwardingSetupSession`):** When any email provider sends
   a "Verify forwarding address" confirmation link or code to
   `{slug}.login-<token>@mail.agent-harbor.com`, Agent Harbor's inbound bridge receives it and
   automatically completes the confirmation or feeds the code back to the running setup automation.
2. **Tier 1 — Shipped Deterministic Playbooks (Full Automation for Major Providers):**
   - **Consumer Gmail (`@gmail.com`) and Workspace without admin delegation:** Google restricts the
     REST API method `users.settings.forwardingAddresses.create` to Workspace service accounts with
     domain-wide delegation. Agent Harbor's Gmail playbook therefore drives Gmail's Forwarding and
     POP/IMAP settings (`mail.google.com`) inside the account's authenticated browser profile via
     `ah browser` to add `<inbound>` (surfacing `LocalDesktop` / `RemoteView` only if Google prompts
     for a brief "Verify it's you" step-up tap), auto-confirms via `ForwardingSetupSession`, leaves
     global forwarding **disabled**, and creates the `from:mail.anthropic.com` filter via
     `#settings/filters` or the `gmail.settings.basic` REST API (`users.settings.filters.create`).
   - **Google Workspace with domain-wide delegation:** zero-touch REST API setup via
     `forwardingAddresses.create(<inbound>)` + `ForwardingSetupSession` auto-confirm +
     `filters.create`.
   - **Outlook / Microsoft 365, Yahoo Mail, Fastmail and Proton Mail** (the rest of the M23 Tier-1
     set), then Zoho and iCloud: shipped `ah browser` and API (Microsoft Graph / Fastmail JMAP
     Sieve) playbooks paired with `ForwardingSetupSession` auto-confirmation. Yahoo Mail's
     documented forwarding is mailbox-wide and needs Yahoo Mail Plus; its playbook configures
     forwarding only when the account's filters can forward per sender, and otherwise stops and
     offers the fallbacks below.
   - Every playbook follows one contract (typed idempotent steps, a first-class "pause for human
     step-up and resume" step, a mandatory visible window outside hermetic tests, and a final
     scope and delivery verification step):
     [Email-Login-Link-Forwarding.md § 4 Tier-1 Playbook Contract](Email-Login-Link-Forwarding.md#4-tier-1-playbook-contract-cm5).
     Part A (2026-10-20) implements the framework and the Gmail and Workspace playbooks. The CLI
     runs their API paths; the settings-UI path runs only against hermetic mocks until the
     visible-window browser backend lands.
3. **Tier 2 — Agent-Driven Interactive Setup (Universal Fallback via `ah browser` and
   `ah desktop`):**
   - For any email provider without a Tier-1 playbook (custom corporate web-mail, self-hosted
     IMAP/web-mail suites, Cloudflare Email Routing, or regional providers), native desktop mail
     apps, or when a provider UI has drifted, Agent Harbor launches an interactive setup agent armed
     with `ah browser` and `ah desktop`.
   - The agent navigates the mail client's filter/forwarding UI in a user-visible window, assists
     with any step-up authentication, automatically retrieves the confirmation code from
     `ForwardingSetupSession`, and verifies that the resulting filter is strictly sender-scoped
     before marking the channel `Verified`.
4. **Fallbacks:**
   - **Manual relay** when no sender-scoped rule is possible (Yahoo without a per-sender forward
     action, a tenant that blocks external forwarding):
     `ah credentials email-forwarding receive --reveal` or the `LoginRequest` code prompt.
     Mailbox-wide forwarding is never a fallback.
   - **Manual forwarding rule:** the developer creates the `from:mail.anthropic.com → <inbound>`
     filter by hand while `ForwardingSetupSession` still auto-confirms the target address.
   - **Opt-in IMAP read (`ImapEmailSource`):** offered only as an explicit, non-default fallback
     with a clear whole-mailbox warning when sender-scoped forwarding is impossible.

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

- ☐ **M20 (CM3)**: 1:1 account + `SessionBundle` vault sealing from the profiles the scan finds,
  batch profile-driven CLI token minting (`claude setup-token`, `codex login`), and convergence onto
  the `ah-vault` XChaCha20-Poly1305 stack (M22).
- ☐ **Safari in the browser scan**: parse `Cookies.binarycookies` (Full Disk Access) so Safari
  sessions appear in `ah credentials scan --browsers`.
- ✓ **AH-M14 (Self-Hosted-Fleet M7)**: Daemon background vault-sync materialization into the local
  registry, reading encrypted-at-rest registry accounts in `ah agent start` through the unlocked
  vault, and deletion tombstones ([Self-Hosted-Fleet.md § 3.6](Self-Hosted-Fleet.md#36-credentials-on-every-executor)).
- ✓ **M23 (CM5 broker wiring; Inbound Email M3B, 2026-10-18)**: the production login-mailbox
  entry point that registers, rotates and revokes an account's inbound login address, opens
  pending logins when a re-login starts and resolves them through `EmailLinkAuthenticator` over the
  shared login mailboxes — owner-scoped `/api/v1/login-mailboxes` routes, `ah credentials
email-forwarding setup|status|rotate|revoke|receive`, revocation by `ah credentials remove`, and
  the `LoginMailChannel` seam (`RestLoginMailChannel` in `ah-cli`) that the email-class login driver
  drives. Production `login-<token>` mail is consumed instead of dropped as
  `unknown_login_address` once a mailbox is set up and a login opened. Calling the seam from the
  live Claude web login remains part of CM5:
  [Email-Login-Link-Forwarding.md § Production Login-Mailbox Entry Point](Email-Login-Link-Forwarding.md#production-login-mailbox-entry-point).
- ◐ **M23 (CM4 / CM5)**: Done (hermetic): the Email-Channel inbound bridge,
  `ForwardingSetupSession` auto-confirmation, Tier-1 deterministic forwarding playbooks
  (`--mode playbook`: Consumer Gmail browser+API, Google Workspace API, Outlook/M365, Fastmail and
  Proton Mail; Yahoo Mail refuses real accounts until its forward path is confirmed live) and the
  Tier-2 interactive agent on web-mail (`--mode agent-interactive`). Remaining: live runs against
  real accounts, the hosted inbound adapter, `--mode auto`, and whether native desktop mail clients
  get an `ah desktop` surface (refused today).
- ⚠ **M24 (CM6)**: `LoginRequest` overdue `expiresAt` sweep across the organizations of a hosted deployment, and the WebUI resume guard.

---

## Implementation

- [`crates/ah-cli/src/credentials/mint.rs`](../crates/ah-cli/src/credentials/mint.rs):
  `ah credentials mint` for `claude` (`claude setup-token`), `codex` (`codex login`), and `gemini`
  (Google OAuth), plus `--from-stdin` and `--from-file` ingestion, and `--full-login`
  (`run_full_login_mint`: endpoints, vault-device check, the CDP transport on the locked profile,
  custody, the vault record through `custody::record_held_in_vault`, shared with `take_custody`).
- [`crates/ah-credentials/src/claude_full_login.rs`](../crates/ah-credentials/src/claude_full_login.rs):
  the full-login mint of § Full-Login Consent Mint and Custody (`mint_full_login`, the one-request
  `CallbackListener`, the `ConsentTransport` trait and its production `CdpConsentTransport` on the
  `cdp_mint` launch, attach and trusted click, the provisional `ClaudeConsentLocators`, the JSON code
  exchange and profile fetch, `FullLoginError`), custody (`store_full_login`: `commit_custody` for a
  new account, an in-place re-authentication under the credential-file lock for one held here) and
  `materialize` (the held refresh through `held::refresh_held_login_while_locked`, so the lock is held
  from the expiry check to the written `.credentials.json`). The PKCE pair and `state` are
  `provider_login::Pkce`. The stored payload is `claudeAiOauth` plus an `ahFullLogin` object holding
  the SHA-256 of the account and organization uuids, which the account check of a later mint
  compares (Claude Code's `claudeAiOauth` carries no identity).
- [`crates/ah-credentials/src/claude_full_relogin.rs`](../crates/ah-credentials/src/claude_full_relogin.rs):
  the re-login (`relogin`, `materialize_or_relogin`, `needs_relogin`) over the `ReloginDriver`
  seam (one consent mint, one email sign-in).
- [`crates/ah-cli/src/credentials/full_login.rs`](../crates/ah-cli/src/credentials/full_login.rs):
  `ah credentials relogin` and `ah credentials materialize`; `ProfileReloginDriver`, the CLI's
  driver (the CDP consent transport, and `email_login::sign_in_account`, the window, channel and
  signed-in record shared with `email-forwarding login`).
- [`crates/ah-cred-test-server/src/claude_oauth.rs`](../crates/ah-cred-test-server/src/claude_oauth.rs):
  the hermetic Claude full-login provider under `/claude-oauth` (authorize page signed in and out,
  approval redirect, authorization-code and rotating refresh grants with reuse detection,
  `/api/oauth/profile`, `/v1/code/sessions` answering `200` only to a grant with
  `user:sessions:claude_code` and `user:profile`, `403` to any other live bearer, `401` otherwise).
- [`crates/browser-credentials-migration/src/scan.rs`](../crates/browser-credentials-migration/src/scan.rs):
  the browser scan (`scan_browsers`, `SERVICE_SIGNATURES`, `detect_sessions`); browser locations in
  [`locations.rs`](../crates/browser-credentials-migration/src/locations.rs); `Local State` /
  `Preferences` readers and value-free cookie metadata reads in
  [`chromium.rs`](../crates/browser-credentials-migration/src/chromium.rs) and `profiles.ini` /
  `prefs.js` in [`firefox.rs`](../crates/browser-credentials-migration/src/firefox.rs); the CLI verb
  in [`crates/ah-cli/src/credentials/scan.rs`](../crates/ah-cli/src/credentials/scan.rs).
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

- [`crates/ah-cli/tests/credentials_full_login_cld_m1.rs`](../crates/ah-cli/tests/credentials_full_login_cld_m1.rs)
  (Linux, real Chromium, the hermetic provider): `full_login_from_vault_runs_cloud_api` mints through
  `ah credentials mint --full-login --browser-profile` with stdin closed, checks the held entry and
  the stored `claudeAiOauth`, lets the access token expire, materializes into a per-account
  `CLAUDE_CONFIG_DIR` (the refresh happens under the held lock, the held copy rotates, no journal is
  left), lists sessions with HTTP 200 using the materialized token, and checks that the materialized
  file and the vault never hold the refresh token and that a setup-token-shaped grant gets 403;
  `full_login_mint_fails_closed_without_storing_anything` covers a signed-out profile, a refused
  grant and `--expect-account-fingerprint` naming another account. Unit tests in
  [`claude_full_login_tests.rs`](../crates/ah-credentials/src/claude_full_login_tests.rs) cover a forged
  `state`, a second callback, a request for another path, `WrongAccount` at mint and at store, an
  inference-only grant, malformed token and profile answers, endpoint validation and the
  re-authentication. `expired_session_relogs_through_email_channel` (same file) revokes the held
  login's token family and signs the profile out: `ah credentials materialize` without
  `--relogin` fails and opens nothing; the CLI's `ProfileReloginDriver` then mints in the real
  Chromium (signed out), signs in through the real CM5 email-login driver against the hermetic
  sign-in site, mints again, stores a re-authentication, and the materialized login lists sessions
  with HTTP 200. Unit tests in
  [`claude_full_relogin_tests.rs`](../crates/ah-credentials/src/claude_full_relogin_tests.rs) cover
  the order of the steps, a sign-in to another account, a failed sign-in, disagreeing pages,
  custody and account checks before any browser, and which refresh failures trigger a re-login.

- [`crates/browser-credentials-migration/tests/browser_scan.rs`](../crates/browser-credentials-migration/tests/browser_scan.rs):
  hermetic fixture homes (Chrome, Brave, Firefox trees with real `Local State`, `Preferences`,
  `profiles.ini`, `prefs.js` and SQLite cookie stores holding dummy values).
  `test_scan_discovers_multi_profile_identities_and_provider_sessions` resolves three Chrome
  profiles' names and emails and their active/expired provider and web-mail sessions;
  `test_scan_never_opens_password_stores_or_reads_cookie_values` plants the password/key stores as
  FIFO tripwires and proves none is opened; `test_scan_reads_cookie_metadata_without_value_columns`
  scans a cookie table that has no value columns; `test_scan_reports_unreadable_metadata_as_issues`
  covers malformed, oversized and non-database files; `test_scan_never_writes_into_browser_directories`
  proves the fixture tree, including a closed Firefox's WAL-mode `cookies.sqlite`, is unchanged.
- [`crates/ah-cli/tests/credentials_scan_browsers.rs`](../crates/ah-cli/tests/credentials_scan_browsers.rs):
  runs `ah credentials scan --browsers` against a fixture home and checks the JSON document, the
  human table, `--browser-home` over `AH_PERSONAL_BROWSER_HOME` precedence and the argument errors.
- [`crates/ah-cli/tests/vault_sync_e2e.rs`](../crates/ah-cli/tests/vault_sync_e2e.rs): verifies
  vault object sealing, blind-relay push/pull round-tripping, and registry materialization across
  devices; `e2e_imported_rotating_logins_never_fan_out_without_a_custodian` (Codex and
  `grok login`), `e2e_imported_google_logins_push_without_include_rotating` (agy and Gemini) and
  `e2e_minted_long_lived_claude_token_syncs_without_include_rotating` cover the import rule above.
  `e2e_added_or_minted_rotating_logins_stay_on_their_device` and
  `e2e_minted_accounts_materialize_on_a_second_device` cover the `add` / `mint` rule (Q59).
- [`crates/ah-cli/tests/credentials_commands.rs`](../crates/ah-cli/tests/credentials_commands.rs):
  verifies `ah credentials mint`, `add`, `import`, `push`, `pull`, and `rotating_credential_warning`.
- [`crates/browser-credentials-migration/tests/session_migration.rs`](../crates/browser-credentials-migration/tests/session_migration.rs):
  verifies `SessionBundle` capture, vault sealing, cross-executor injection, and DBSC refusal.
