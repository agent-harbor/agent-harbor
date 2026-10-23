# Remote LLM Proxy: Google OAuth Logins (agy)

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: how the proxy serves agy's Google login without
> custody while the device's agy runs with a placeholder.

_Implementation status:_ ✓ the proxy side (`ah_credentials::google_login`:
the login shape, the refresh grant and the in-memory token cache;
`llm_api_proxy::remote::injection`, `auth_host`), the device placeholder
(`ah_credentials::held_placeholder`, shape `agy-google`; the session-scoped
home of `ah-cli`'s `agent::remote_llm_proxy::held_placeholder`), the
interception of `oauth2.googleapis.com` and the per-host CA check
(decision Q32; Verification below), checked against the real agy 1.4.5.

**Problem.** agy (the AntiGravity CLI) signs in with a Google account. Its
login carries a Google OAuth refresh token, so the proxy's rotating-credential
guard (`CredentialKind::rotates_on_use`, Q10) refused it with
`remote_proxy_rotating_credential_unsupported`, although Google refresh
tokens do not rotate: a refresh returns no new refresh token, and the token
stays valid until it is revoked, unused for six months or otherwise expired
([Google: Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)).
Sync already treats such a login as shareable for that reason
(`RefreshTokenSemantics::of`, [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md)).

**Scope.** An agy login of the Google-account kind, the `StoredToken` of
[3rd-Party-Agents/AntiGravity.md](3rd-Party-Agents/AntiGravity.md#credentials)
with `auth_method` `consumer`, a non-empty `token.refresh_token` and
`token.access_token`. A `gcp` login is not served
(`remote_proxy_unsupported_credential`): agy 1.4.5 does not refresh it but
starts its interactive login (observed), so its refresh grant is unknown.
Gemini CLI's Google login keeps the Q10 refusal; no placeholder shape is
defined for it.

## Serving without custody

The login is served from the proxy host's registry like a static key or a
setup token: no holder record, no refresh journal, no retirement of other
copies, no tombstone. Copies of a non-rotating login do not invalidate each
other, so the single-holder machinery of [single-holder ownership](Remote-LLM-Proxy-Held-Logins.md) has
nothing to protect; the same account may also be synced to devices by
`ah credentials push` as today. The device does not need it either way: the
device's agy runs with a placeholder (below). The recorded kind does not
matter: an agy account an earlier release recorded `rotating-token` is
served too, because whether a refresh token rotates is the provider's
property ([`RefreshTokenSemantics::of`](../crates/ah-credentials/src/kind.rs)),
not the account's.

**Refresh on the proxy host.** The stored access token expires after an
hour, so the proxy refreshes it itself, as agy would:

| Endpoint                                   | Grant                                                                                                                                                        | Kept                                                    |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------- |
| `POST https://oauth2.googleapis.com/token` | form-encoded `grant_type=refresh_token&refresh_token=…&client_id=…&client_secret=…`, agy's Google-account OAuth client (§ Where the OAuth client comes from) | `access_token` and its expiry (`expires_in`), in memory |

**Where the OAuth client comes from.** A refresh token is bound to the OAuth
client it was issued to, so the proxy must present agy's own `client_id` and
`client_secret`. agy does not store them in its login files, and Agent Harbor
**never hard-codes the secret**: a committed secret (even a public installed-app
one Google does not treat as confidential,
<https://developers.google.com/identity/protocols/oauth2/native-app>) is a
committed credential, which the campaign rules and secret-scanning push
protection forbid. Instead the client is **recorded alongside the login** in
the account's stored payload (`google_oauth_client` =
`{"client_id", "client_secret"}`, the secret one value or an array of
candidates). `ah credentials add` / `import` of an agy `consumer` login on a
proxy store records it, scanning the installed agy binary for the secret
(`ah_agents::antigravity::agy_google_oauth_client`, which locates agy by
`AH_AGY_BINARY` else `PATH` and reads the `client_secret` pattern Google
issues: the installed-app prefix and 28 characters, cut at that length
because agy is a Go binary whose string literals are laid out back to back,
so a secret is directly followed by the next literal — in agy 1.4.5 by a
word, and by another secret). The `client_id` is a public, documented identifier (not a secret),
and defaults to the one in
[3rd-Party-Agents/AntiGravity.md](3rd-Party-Agents/AntiGravity.md#credentials)
when the record names none. Because nothing in the binary reliably pairs a
secret with a client id and a release may embed several, the record carries
every secret candidate and the proxy's refresher tries each, caching the one
the provider accepts (a wrong one answers `invalid_client`, which consumes no
token). When no client is recorded and none can be sourced, the login cannot
be refreshed: the proxy answers `remote_proxy_google_login_needs_login` with
the reason `oauth_client_unavailable`, and the fix is to run `ah credentials
import agy` on the proxy host where agy is installed. An operator may also
record the client by hand in the payload (for a host without an agy binary).

- **When.** Before a request is injected, when the cached access token
  expires within five minutes (agy itself, a Go `oauth2.TokenSource`,
  refreshes ten seconds before `expiry`; the wider margin keeps a long
  streaming request inside the token's life), and after an upstream `401`
  answered to a request that carried the current access token (the `401`
  is then passed on, as for a held login, Q21). One refresh in flight per
  account (an in-process single-flight); requests that need it wait for it.
  The stored access token is used first while it is valid.
- **Nothing is written back.** The refreshed access token lives in the
  proxy's memory only, keyed by the account and the SHA-256 of the stored
  refresh token. The key file is not rewritten: its refresh token stays
  valid, and leaving the file alone keeps the account's vault object stable
  for sync. A restart refreshes once more. A re-imported or re-added login
  (another refresh token) starts a new cache entry. A `refresh_token` in
  Google's answer (Google sends none for a refresh grant) is ignored.
- **The endpoint is overridable** only as the other refresh endpoints are:
  `serve-remote --route oauth2.googleapis.com=URL` (with `--upstream-ca-cert`
  for a simulated provider's CA).
- **Failures.** A rejection (`400 invalid_grant`, a `401`, `invalid_client`)
  is `remote_proxy_google_login_needs_login` (`502`): the login was revoked,
  expired unused or belongs to another client; the operator signs in again
  and re-imports it on the proxy host (`ah credentials import agy`, `ah
credentials reauth`). The rejection is remembered for that refresh token,
  so the proxy does not ask Google again until the stored login changes. An
  unreachable endpoint, a `5xx` or an unparseable answer is
  `remote_proxy_google_login_refresh_unavailable` (`503` with `Retry-After`),
  retried at most once per 30 seconds per account. Both refuse the capture
  session too, so a launch fails before agy starts.
- **Hosts.** The access token is presented, as `Authorization: Bearer` in
  place of the placeholder, to agy's Cloud Code hosts
  (`cloudcode-pa.googleapis.com`, `daily-cloudcode-pa.googleapis.com`,
  `businessaicode.googleapis.com`) and to agy's **identity host**
  `www.googleapis.com` for its user-info lookup only: `GET
/oauth2/v2/userinfo` (or `/oauth2/v3/userinfo`). agy 1.4.5 refuses to
  start without it ("Eligibility check failed: failed to fetch user info:
  401 Unauthorized", observed with the placeholder sent to Google), so the
  host is intercepted (it joins the intercepted set and the CA's name
  constraints). Every other request there is refused with `403`
  `remote_proxy_identity_path_refused` before any credential is looked up
  or anything is forwarded: the host serves every Google API, and the
  login's token (whose scopes include `cloud-platform`) must reach none of
  them. The answer gives the device the account's e-mail and name, which
  identify the account but grant nothing. A session for another agent's
  account is refused there as on any host its credential does not belong to
  (`remote_proxy_host_not_served_by_account`), so no agent's traffic to
  `www.googleapis.com` is forwarded with any credential.
- **Only the sessions that need them route the Google hosts.**
  `oauth2.googleapis.com` and `www.googleapis.com` serve far more than agy:
  any process an agent starts (`gcloud`, Google client libraries, a `curl`
  of a Google API) reaches them with the device's own Google credentials,
  and the proxy answers only a placeholder refresh and the user-info lookup
  there. So they are **session-scoped**
  (`ah_domain_types::REMOTE_PROXY_SESSION_SCOPED_HOSTS`): the device relay
  forwards them to the proxy only when the launcher names them
  (`raw-tls-mitm-launch --remote-proxy-session-host HOST`), which `ah` does
  for a session whose capture-session answer carries the `agy-google`
  placeholder. Every other session, of agy too when it is not served a
  Google login, tunnels them from the device like any other host (Q8). They
  stay in the intercepted set and the CA's name constraints, so the proxy
  can serve them when asked; the token endpoints of the rotating logins
  (`auth.openai.com`, `auth.x.ai`) stay routed for every session (Q26).

## What the device's agy sees

The capture-session `201` answer carries the descriptor
`{"shape": "agy-google", "auth_method": "consumer"}`. The device writes a
placeholder `StoredToken`:

```json
{
  "auth_method": "consumer",
  "token": {
    "access_token": "<unsigned JWT-shaped placeholder>",
    "token_type": "Bearer",
    "refresh_token": "ah-proxy-managed",
    "expiry": "<one year ahead, RFC 3339>"
  }
}
```

- **Where.** agy 1.4.5 reads its login from
  `$HOME/.gemini/antigravity-cli/antigravity-oauth-token` and ignores
  `GEMINI_DIR` for it (observed; AntiGravity.md), so the placeholder needs
  a `HOME` of its own. The launch makes a **session-scoped home**
  (`held-login-<id>`, mode `0700`, under `.agent-harbor/held-login/` of the
  agent's managed home, as for Codex and grok): every entry of the managed
  home is linked into it, except `.gemini`, which is rebuilt one level at a
  time so that the two token files (the CLI file above and
  `.gemini/jetski-standalone-oauth-token`, which older releases read) are the
  placeholder and both keyring-unavailable markers
  (`.gemini/antigravity-cli/cache/` and `.gemini/cache/`) are fresh; every
  other entry, conversations and settings included, is a link to the managed
  home's own. `HOME`, `USERPROFILE` and `GEMINI_DIR` point into it. The
  managed home's own login is never written, so the device's non-remote agy
  launches keep their lineage, and the placeholder is never imported
  (`is_placeholder_login`).
- **The OS keyring.** agy reads the OS keyring before its token file unless
  a keyring-unavailable marker is less than an hour old, so the fresh
  markers keep it on the placeholder (the existing rule of AntiGravity.md
  § Known limitations applies: a session that outlives the marker's hour may
  read a keyring login of the device's own, which the proxy then replaces on
  every Cloud Code request).
- **agy never refreshes during a session.** agy refreshes only when its
  token's `expiry` has passed (observed with agy 1.4.5: a Cloud Code `401`
  answered to an unexpired token is reported as an error, not refreshed),
  and the placeholder's is a year ahead. When it does refresh (the test seam
  `_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS`), its grant goes to
  `oauth2.googleapis.com`, which the proxy intercepts as an auth host
  ([§ What the device's agent sees](Remote-LLM-Proxy-Placeholder-Logins.md#what-the-devices-agent-sees)): a grant carrying the placeholder is
  answered with the held logins' answer (`{"access_token": <new
placeholder>, "refresh_token": "ah-proxy-managed", "token_type": "Bearer",
"expires_in": <one year>}`; agy stores the access token and its expiry
  and keeps the placeholder refresh token, observed), a grant carrying any
  other refresh token is refused with `403`
  `remote_proxy_device_refresh_token_refused`, and everything else there
  (device-code requests) with `403` `remote_proxy_auth_host_refused`. The
  answer is never `400 invalid_grant`: agy 1.4.5 answers that by starting
  its interactive login (observed).
- **Hosts the proxy does not intercept.** agy also reaches its feature
  catalog (`antigravity-unleash.goog`), its updater and telemetry
  (`play.googleapis.com`, which it sends its access token to). These are not
  intercepted (the relay tunnels them from the device, Q8), so telemetry
  carries only the placeholder; agy 1.4.5 completes its turn when they fail
  (observed with the relay refusing them).

## Verification

`crates/llm-api-proxy/tests/remote_google_login.rs` (the proxy and a
simulated Google token endpoint behind `--route oauth2.googleapis.com=…`,
with test clients as devices): a capture session for an agy Google account
is issued with the `agy-google` descriptor; Cloud Code requests carry the
access token the proxy obtained, never the placeholder; an expiring access
token is refreshed on the proxy host once per expiry with agy's grant shape
(the stored refresh token, form-encoded) and an upstream `401` refreshes it;
the key file is unchanged; the identity host forwards the user-info lookup
and refuses another Google API with `remote_proxy_identity_path_refused`;
a placeholder refresh grant to
`oauth2.googleapis.com` is answered without reaching the simulator, and one
with another refresh token is refused; a rejected refresh is
`remote_proxy_google_login_needs_login` at the capture session and on
requests (and is not retried for the same refresh token), a `5xx` is
`..._refresh_unavailable` with `Retry-After`, a `gcp` login is
`remote_proxy_unsupported_credential`; the client secret is read from the
account's recorded `google_oauth_client` (a fake value, not a real
secret), and an account with no recorded client answers
`remote_proxy_google_login_needs_login` (`oauth_client_unavailable`); a CA
rotated for Q26 only (without
the Google hosts) refuses the capture session with
`remote_proxy_ca_rotation_required` while a held Codex session is served,
and both are served after `rotate-ca`
(`agy_google_login_is_served_and_refreshed_on_the_proxy_host`,
`google_login_failures_and_the_per_host_ca_rule`).
`crates/ah-cli/tests/held_login_remote_launch_e2e.rs`,
`e2e_real_agy_runs_on_a_proxy_google_login_and_its_refresh_never_reaches_google`
runs the real agy (`AH_AGY_BINARY`, else `PATH`; 1.4 or newer, else
skipped) through `ah agent start` in remote mode against the simulated token
endpoint and Cloud Code (`llm-api-proxy test-server`): no refresh token on
the device, the turn completes, the proxy refreshes on expiry with the
client secret recorded from the agy binary under test (the simulator accepts
exactly those candidates; no secret is hard-coded, in the test or the
product), and agy's own
refresh with an expired placeholder is answered by the proxy and never
reaches the simulated Google endpoint. The device's agy runs with temporary
homes and fresh keyring-unavailable markers, so neither the host's agy login
nor its keyring is read, and the relay's test seam
(`_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS`) refuses the hosts the proxy does
not intercept. Observed on 2026-10-23 with agy 1.4.5 (Linux musl release):
the turn completed through the proxy with two proxy-side refreshes; its
user-info lookup and every Cloud Code request upstream carried the proxy's
access token; with an expired placeholder it sent two refresh grants to
`oauth2.googleapis.com` (one per credential stack), both answered by the
proxy, and kept the placeholder refresh token; the relay refused its
connections to `antigravity-unleash.goog`, `play.googleapis.com` and the
Playwright download hosts (`*.azureedge.net`), which did not keep it from
completing the turn. Simulator note: agy first asks for a conversation title,
which the Cloud Code test server answers from the scenario, so its scenario
carries the answer twice.

## Decisions

Resolved open questions of this part. The index of every decision
(Q1-Q32) is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

- **agy's Google login through the proxy.** The proxy refused agy's Google
  OAuth login as rotating because it carries a refresh token, although
  Google refresh tokens do not rotate (the rule `c7326da697` applied to
  `push`).

  _Resolved (Q32, 2026-10-22):_ the proxy serves an agy `consumer` login
  from its registry **without custody** (no holder record): copies of a
  non-rotating login do not invalidate each other, so single-holder
  ownership protects nothing here. The proxy refreshes the access token
  itself at `oauth2.googleapis.com/token` with agy's own client and grant
  shape (observed); the client id is public and documented while the client
  **secret is never hard-coded** — it is recorded with the login
  (`google_oauth_client`) by `ah credentials add`/`import`, scanned from the
  installed agy binary, with `remote_proxy_google_login_needs_login`
  (`oauth_client_unavailable`) when none is available. The proxy keeps the
  refreshed token in memory and injects it on agy's
  Cloud Code hosts. The device's agy runs with a placeholder login in a
  session-scoped home (agy 1.4.5 reads its login from `$HOME` regardless of
  `GEMINI_DIR`) with the keyring markers fresh, and `oauth2.googleapis.com`
  is intercepted as an auth host so agy's own refresh of the placeholder is
  answered by the proxy and never reaches Google. `www.googleapis.com` is
  intercepted for agy's user-info lookup only (agy will not start without
  it; every other path there is refused). The CA rule of Q26 becomes per
  host, for the auth hosts and the identity host
  ([§ Google OAuth logins (agy)](#remote-llm-proxy-google-oauth-logins-agy)).
