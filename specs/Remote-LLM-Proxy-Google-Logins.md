# Remote LLM Proxy: Google OAuth Logins (agy, Gemini CLI)

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: how the proxy serves agy's and Gemini CLI's
> Google logins without custody while the device's agent runs with a placeholder.

_Implementation status:_ ✓ the proxy side (`ah_credentials::google_login`:
the login shape, the refresh grant and the in-memory token cache;
`llm_api_proxy::remote::injection`, `auth_host`), the device placeholder
(`ah_credentials::held_placeholder`, shape `agy-google`; the session-scoped
home of `ah-cli`'s `agent::remote_llm_proxy::held_placeholder`), the
interception of `oauth2.googleapis.com` and the per-host CA check
(decision Q32; Verification below), checked against the real agy 1.4.5.
✓ Gemini CLI's "Sign in with Google" login (decision Q48, [§ Gemini CLI](#gemini-cli)):
the same refresher with Gemini CLI's client, the placeholder shape
`gemini-google`, the token-info answer on `oauth2.googleapis.com`, checked
against the real Gemini CLI 0.64.0 and 0.40.1.
☐ The replay of a request after a refreshed `401`
([§ Serving without custody](#serving-without-custody), the _When._ item).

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
Gemini CLI's Google login is served the same way since decision Q48
([§ Gemini CLI](#gemini-cli)); this section and the next two describe agy,
and § Gemini CLI only what differs.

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
candidates). `ah credentials add` / `import` of an agy `consumer` login
records it on **every** store, not only on the proxy's (Q51), scanning the
installed agy binary for the secret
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
token).

**The client travels with the login** (Q51). It is part of the account's
stored payload, so it is inside everything that carries the login: the
sealed registry object a `push` uploads (an agy login is not rotating, so a
plain `push` seals it) and, for a rotating login, the handover object. A
login imported on a device where agy is installed therefore reaches the proxy
host with its client, and the proxy host needs no agy of its own. Where the
login arrives without one (a device without agy, or a release before Q51),
`ah credentials pull` **on the proxy store** records the client from the agy
installed on the proxy host for every servable Google login that has none;
it never replaces a recorded client. The secret is never in source: it is
always read at run time from an installed agy binary. `add` / `import` on a
device without agy print a note that the client was not recorded.

When no client is recorded, the login cannot be refreshed: the proxy answers
`remote_proxy_google_login_needs_login` with the reason
`oauth_client_unavailable`, and **no refresh is attempted**. Its message says
so ("has no Google OAuth client recorded with it … no refresh was attempted")
and names the fix: install agy on the proxy host and run `ah credentials
pull` there, or push the login again from a device whose `import` recorded
it. It is never the message of a rejection ("Google rejected the refresh"),
and it is not remembered like one: once the client is recorded the next
connection refreshes. An operator may also record the client by hand in the
payload.

- **When.** Before a request is injected, when the cached access token
  expires within five minutes (agy itself, a Go `oauth2.TokenSource`,
  refreshes ten seconds before `expiry`; the wider margin keeps a long
  streaming request inside the token's life), and after an upstream `401`
  answered to a request that carried the current access token. A refresh
  after a `401` that succeeds is followed by **one replay** of that request
  with the new access token, and the replay's answer is the one the agent
  receives: agy and Gemini CLI report a `401` to an unexpired token as an
  error and do not retry it ([§ What the device's agy sees](#what-the-devices-agy-sees),
  [§ Gemini CLI](#gemini-cli)), so a `401` passed on would fail the
  agent's request although the login works. The replay has the conditions
  of a switch's replay
  ([Remote-LLM-Proxy-Account-Selection.md § Runtime switching and wait-out](Remote-LLM-Proxy-Account-Selection.md#runtime-switching-and-wait-out)):
  the `401`'s whole body (at most 64 KiB) is read before any byte of it is
  passed on, and the body sent again is the one the agent sent. A `401`
  whose body is larger, a `401` to the replay itself, and the organization
  refusal are passed on; a refresh that fails answers as § Failures says.
  This differs from a held login, whose `401` is passed on for the agent's
  own recovery to retry (Q21). One refresh in flight per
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
  session too, so a launch fails before agy starts. A login with no
  recorded OAuth client has the code of a rejection but its own message, and
  sends no grant (§ Where the OAuth client comes from, Q51).
- **Scopes** (RLP-AREQ9). agy's cloud Remote Agents need the OAuth scope
  `https://www.googleapis.com/auth/aicode`, which agy asks for at sign-in
  (1.5.18) and an older login was not granted. Google names the granted
  scopes in every refresh answer; the proxy keeps them with the access
  token. While they lack `auth/aicode`, a request to
  `aicode.googleapis.com` is refused `403`
  `remote_proxy_google_login_scope_missing`, naming the account, the scope
  and the fix (sign in with a current agy and re-import the login on the
  proxy host), before anything is forwarded, and the refresh logs the same
  warning on the proxy host. The login keeps serving its other hosts.
  Forwarded, the request would meet Google's refusal, which agy answers by
  signing its placeholder login out. Before the first refresh the scopes
  are unknown and Google decides.
- **Hosts.** The access token is presented, as `Authorization: Bearer` in
  place of the placeholder, to agy's Cloud Code hosts
  (`cloudcode-pa.googleapis.com`, `daily-cloudcode-pa.googleapis.com`,
  `businessaicode.googleapis.com`), to agy's cloud Remote Agents host
  `aicode.googleapis.com`
  ([RLP-AREQ9](Remote-LLM-Proxy.md#rlp-areq9-agys-cloud-remote-agents-aicodegoogleapiscom-and-remote-control-rpcs-are-served-by-the-remote-proxy);
  `agy --remote-agent`'s HTTP/2 gRPC calls, the paths in
  [LLM-Request-Capture.md](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote)
  "Path allowlist"; like the Cloud Code hosts it is relayed for every
  session, and it is an optional CA host: a CA generated before RLP-AREQ9
  refuses it with `remote_proxy_ca_rotation_required` and keeps serving the
  rest until `serve-remote rotate-ca`), and to agy's **identity host**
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

- **Where.** agy reads its login from `antigravity-oauth-token` in its
  **app data directory**, `$HOME/.gemini/<--app_data_dir>` (default
  `antigravity-cli`), and ignores `GEMINI_DIR` for it (observed with agy
  1.2.3, 1.3.5, 1.4.5 and 1.4.7; [AntiGravity.md § Where the app data
  directory is](3rd-Party-Agents/AntiGravity.md#where-the-app-data-directory-is)),
  so the placeholder needs a `HOME` of its own. The launch makes a
  **session-scoped home** (`held-login-<id>`, mode `0700`, under
  `.agent-harbor/held-login/` of the agent's managed home, as for Codex and
  grok): every entry of the managed home is linked into it, except
  `.gemini`, which is rebuilt one level at a time down to every app data
  directory the launch's arguments may select (below), so that each one's
  token file is the placeholder and its keyring-unavailable marker
  (`<directory>/cache/`) is fresh. The jetski file
  `.gemini/jetski-standalone-oauth-token` (none of the traced releases opened it)
  is the placeholder too and its marker (`.gemini/cache/`) fresh. Each app
  data directory also holds **its own onboarding state and settings**,
  never links to the prepared home's: its state file `jetski_state.pbtxt`
  (agy 1.5.18) records every onboarding step finished
  (`post_onboarding.completed_steps`: the manager welcome, the usage mode,
  the agent configuration and the added workspace) and nothing else, no
  installation id and no account; its `settings.json` sets
  `enableTelemetry` to `false` (agy's usage-data sharing off), on top of the
  prepared directory's settings when the prepared home is one Agent Harbor
  owns, never the device's own home's; and its `cache/onboarding.json` says
  onboarding is complete. So agy opens no first-run onboarding dialog, whose
  data-sharing consent is pre-ticked yes and which an automated keystroke
  could confirm, and a session never writes through to the device's own agy
  profile. Every other entry, conversations included, is a link to the
  managed home's own. `HOME`, `USERPROFILE` and `GEMINI_DIR` point into it.
  The managed home's own login is never written, so the device's
  non-remote agy launches keep their lineage, and the placeholder is never
  imported (`is_placeholder_login`). Sources of the seeded keys: the
  `post_onboarding.completed_steps` names are the
  `POST_ONBOARDING_STEP_TYPE_*` values in agy 1.5.18's binary, and the
  shape is that of the state file of an agy whose onboarding was finished;
  `enableTelemetry` is a settings key in the same binary, the one Agent
  Harbor already seeds in a home it owns. Limits, open for the operator:
  whether `enableTelemetry` is the same choice as the dialog's
  data-sharing tick is not known (the binary also syncs a telemetry
  setting from its server, `syncTelemetryFromServer`, with a
  `SetTelemetryEnabled` call), so agy may keep the data-sharing choice per
  account on Google's side, which a local seed does not change; and
  whether Agent Harbor checks that account-level setting is not decided.
- **Which app data directories** (decision Q58). The default one, and the
  one each `--app_data_dir` among agy's arguments names — the operator's
  arguments after `--` (`ah agy … -- --app_data_dir=antigravity`, as
  the fleet's launches pass them) — read as agy reads them: `--app_data_dir=X`,
  `-app_data_dir=X`, `--app_data_dir X` and `-app_data_dir X`; the value of
  another option that takes one (`--add-dir --app_data_dir=x`) and anything
  after `--` are not occurrences. agy uses the last occurrence; the launch
  serves every one, so a misread argument can add a directory but never miss
  the one agy reads. The value is joined to `.gemini` and cleaned lexically
  as agy cleans it (`a/../b` is `b`, an empty value is `.gemini` itself, `~`
  is a literal name). An absolute value is passed over: agy refuses to start
  with it (`must not be absolute`). A value whose `..` components lead out
  of `HOME` is **refused** before agy starts, naming the value: agy would
  read its login outside the session-scoped home, where the placeholder
  cannot be written without writing into a directory the session does not
  own. The device's own login in a named directory is neither linked nor
  changed, and no real credential is copied into the session home.
- **What agy creates in a rebuilt directory stays in the session home**
  (open). An entry the managed home's counterpart already has is a link,
  so agy's writes into it (conversations, `brain/`, settings) reach the
  managed home. An entry it does not have yet, such as the whole content of
  a named app data directory agy has never used in that home, is created in
  the session home's rebuilt directory and is removed with it (a later
  launch removes session homes older than seven days), so the next
  launch does not see that session's conversations. This held for the
  default directory before Q58 too. _Fix direction:_ move such entries into
  the managed home when the session ends, as the host-home projection
  returns its state (`return_agy_state_to_host`), never replacing an entry
  the managed home has meanwhile gained and never moving the login file or
  the markers.
- **The OS keyring.** agy reads the OS keyring before its token file unless
  a keyring-unavailable marker is less than an hour old. The launch keeps
  the markers fresh for as long as the session runs
  ([AntiGravity.md § Launching a stored account](3rd-Party-Agents/AntiGravity.md#launching-a-stored-account-ah-agy---account-name)),
  so agy stays on the placeholder for the whole session and never reads a
  keyring login of the device's own.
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

## Gemini CLI

Decision Q48 (Coverage G8). Gemini CLI's "Sign in with Google" login
(`selectedType` `oauth-personal`) is a Google OAuth login of an installed-app
client, like agy's, so the design above applies unchanged except as
follows. Read from Gemini CLI's open-source tree
(<https://github.com/google-gemini/gemini-cli>, `packages/core/src/code_assist/`
`oauth2.ts`, `server.ts`, `setup.ts`; `packages/core/src/core/contentGenerator.ts`;
`packages/core/src/utils/paths.ts`) at 0.65.0-nightly and the installed
0.64.0 and 0.40.1 packages, and observed with the real 0.64.0 and 0.40.1
binaries.

**The login.** Gemini CLI keeps it in `~/.gemini/oauth_creds.json` (the
`Credentials` object of Google's Node client library `google-auth-library`:
`access_token`, `refresh_token`, `expiry_date` in milliseconds, `scope`,
`token_type`, `id_token`), where `~` is `GEMINI_CLI_HOME` when set, else
`HOME`. It uses no OS keyring for this login unless
`GEMINI_FORCE_ENCRYPTED_FILE_STORAGE=true` (then an encrypted file of its
own); its cached account e-mail is `~/.gemini/google_accounts.json`. `ah
credentials import gemini` (and `add gemini`) store the file under the key
`oauth_creds.json` beside `google_accounts.json` and `settings.json`.
`ah_credentials::google_login::GoogleLogin::of` serves a Gemini account
whose `oauth_creds.json` (or a bare one) carries a non-empty
`refresh_token`; a credential of another `type` than `authorized_user` (an
Application Default Credentials file) is `remote_proxy_unsupported_credential`;
an API-key account (`GEMINI_API_KEY`) is not a Google login and is served
as a static key on the Gemini API (below).

**The refresh and the client.** Gemini CLI refreshes with
`google-auth-library`'s `refreshTokenNoCache`: the same form-encoded grant
to `oauth2.googleapis.com/token` as agy's, with Gemini CLI's own client:
the public id `681255809395-…apps.googleusercontent.com`
(`ah_credentials::google_login::GEMINI_CLIENT_ID`) and an installed-app
secret its open-source code embeds as `OAUTH_CLIENT_SECRET` (the source
says such a secret "is obviously not treated as a secret"). The operator
rule "never commit secrets" (and secret-scanning push protection) applies
to it all the same, so it is sourced at run time like agy's: `ah
credentials add` / `import gemini` records it on every store
(`google_oauth_client`) from the Gemini CLI installed on that host
(`ah_agents::gemini::gemini_google_oauth_client`: the executable named by
`AH_GEMINI_BINARY`, else `gemini` on `PATH`; the scripts a wrapper names and
their sibling chunks, a `bundle/` directory, and the core package's
`dist/src/code_assist/oauth2.js`, which covers the npm bundle, the Nix
0.40 bundle and the Nix 0.64 unbundled packages; only a file that also
contains the client id contributes a secret). It travels with the login, and
`pull` on the proxy store records a missing one, as for agy (Q51). Without a
recorded client the proxy answers `remote_proxy_google_login_needs_login`
(`oauth_client_unavailable`) without attempting a refresh, and its message
says so and names `ah credentials pull` on the proxy host. Gemini CLI
refreshes five minutes before `expiry_date`
(`eagerRefreshThresholdMillis`) and, with an `expiry_date` set, never after
a `401`; the proxy's own margin and `401` rule (a refresh, then one replay)
are agy's.

**Hosts.** The access token is presented as `Authorization: Bearer` on
Gemini CLI's Code Assist host `cloudcode-pa.googleapis.com` only
(`llm_api_proxy::remote::injection::google_login_hosts`; `CODE_ASSIST_ENDPOINT`
of `server.ts`: `/v1internal:loadCodeAssist`, `onboardUser`,
`listExperiments`, `retrieveUserQuota`, `fetchAdminControls`,
`streamGenerateContent` and others, all on the Q42 Cloud Code allowlist),
and for the user-info lookup on `www.googleapis.com` (`GET
/oauth2/v2/userinfo`, which Gemini CLI makes when it has no cached account;
a failure is not fatal). It is never presented on
`generativelanguage.googleapis.com`: a Google-login session's request there
is refused before anything is forwarded, and an API-key session's request
on `cloudcode-pa.googleapis.com` likewise. A Gemini session and an agy
session on `cloudcode-pa.googleapis.com` are told apart by their capture
session's account: each credential carries its own agent's host list.

**Token info.** At start Gemini CLI checks its stored login with Google's
token-info endpoint (`client.getTokenInfo(token)`: `POST
https://oauth2.googleapis.com/tokeninfo` with the access token as a bearer)
and, when that fails, discards the login and starts its interactive
sign-in. The proxy answers that lookup on the auth host itself when the
token is one of its placeholder access tokens and the session's account is
a Google login it can serve now
(`PlaceholderDescriptor::token_info`: Gemini CLI's client id as `azp` and
`aud`, its scopes, `expires_in` the seconds left before the placeholder's
`exp`, no user). A lookup of any other token is refused with `403`
`remote_proxy_auth_host_refused`; nothing is forwarded.

**What the device's Gemini CLI sees.** The capture-session `201` answer
carries `{"shape": "gemini-google"}`. The launch makes a session-scoped
`HOME` (`held-login-<id>`, as agy's): every entry of the prepared home is
linked except `.gemini`, which is a real directory linking every entry of
the prepared `.gemini` except `oauth_creds.json`, `google_accounts.json`
(the device's own account) and `settings.json`. It holds the placeholder
`oauth_creds.json`:

```json
{
  "access_token": "<unsigned JWT-shaped placeholder>",
  "refresh_token": "ah-proxy-managed",
  "scope": "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile",
  "token_type": "Bearer",
  "expiry_date": "<one year ahead, milliseconds>"
}
```

(no `id_token`, which would carry the account's identity), and a copy of
the prepared `settings.json` with `security.auth.selectedType`
`oauth-personal`: Gemini CLI takes its auth type from its settings before
its environment, so the adapter's settings for a placeholder key would
otherwise win. `HOME`, `USERPROFILE` and `GEMINI_CLI_HOME` point at the
directory. Every remote-mode Gemini CLI launch also removes the variables
that would take it around the proxy or off the session's account
(`GOOGLE_GEMINI_BASE_URL`, `CODE_ASSIST_ENDPOINT`,
`CODE_ASSIST_API_VERSION`, `GOOGLE_GENAI_USE_VERTEXAI`,
`GOOGLE_GENAI_USE_GCA`, `GOOGLE_CLOUD_ACCESS_TOKEN`,
`GOOGLE_APPLICATION_CREDENTIALS`, `GEMINI_CLI_USE_COMPUTE_ADC`,
`CLOUD_SHELL`, `GEMINI_FORCE_ENCRYPTED_FILE_STORAGE`, `GEMINI_CLI_HOME`)
with the credential variables. The relay forwards `oauth2.googleapis.com`
and `www.googleapis.com` for this session only, as for agy. Gemini CLI's
own refresh of the placeholder (at the test seam's short lifetime) goes to
`oauth2.googleapis.com/token` and is answered with the placeholder pair; it
keeps the placeholder refresh token (observed with 0.64.0 and 0.40.1).

**Trust and proxying.** Gemini CLI is a Node program: it honours
`HTTPS_PROXY` (its own fetch dispatcher and `google-auth-library`'s
transporter) and `NODE_EXTRA_CA_CERTS`, which the relay sets
(`TrustEnvFlags::for_agent`). macOS is untested.

**API keys.** A Gemini API-key account is a static key: the device runs
with the remote-mode placeholder in `GEMINI_API_KEY` (and `selectedType`
`gemini-api-key`), and the proxy presents the stored key in
`x-goog-api-key` on `generativelanguage.googleapis.com`, removing the
agent's header and any `key=` query parameter.

**Known limits.** Gemini CLI also reads `.env` files (`.gemini/.env`, `.env`
from the working directory up, and the home's); a variable there that the
launch removed (`CODE_ASSIST_ENDPOINT`, say) would take its requests
elsewhere. They would carry only the placeholder: the proxy presents the
account only on its own hosts. The launch's check of such settings is specified
in [Remote-LLM-Proxy-Launch.md](Remote-LLM-Proxy-Launch.md#settings-that-would-take-the-session-off-the-proxy)
(☐ planned). Gemini CLI's telemetry (`play.googleapis.com`)
is not intercepted (Q8); it carries no credential of the proxy's.

## Verification

`crates/llm-api-proxy/tests/remote_google_login.rs` (the proxy and a
simulated Google token endpoint behind `--route oauth2.googleapis.com=…`,
with test clients as devices): a capture session for an agy Google account
is issued with the `agy-google` descriptor; Cloud Code requests carry the
access token the proxy obtained, never the placeholder; an expiring access
token is refreshed on the proxy host once per expiry with agy's grant shape
(the stored refresh token, form-encoded) and an upstream `401` refreshes it
and the same request is answered with the new token;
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
skipped; the launch is pointed at it with `AH_ANTIGRAVITY_BINARY`, the
variable the agy adapter reads) through `ah agent start` in remote mode against the simulated token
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

App data directories (Q58). `held_login_remote_launch_e2e.rs`,
`e2e_agy_placeholder_is_written_where_its_app_data_dir_reads_it`: a
stand-in agy that reads its login where agy does (the last
`--app_data_dir`, else `antigravity-cli`) and prints agy's sign-in prompt
and fails when the placeholder is not there is launched through `ah agy …
-- <arguments>` in remote mode with `--app_data_dir=antigravity` and with
`--app_data_dir first -app_data_dir sub/dir`: it reads the placeholder
from that directory of the session home, also once the managed home's
directory holds a login of the device's own, which is unchanged and not
linked, while the directory's other entries are links to the managed home's;
`--app_data_dir=../../outside` is refused before agy starts. The real-agy
check above adds a third launch with `--app_data_dir=antigravity` (the
managed home's `antigravity` directory holding settings and onboarding but
no login): the turn completes and no sign-in starts. Observed on 2026-10-25
with agy 1.4.5 and 1.4.7 (Linux musl releases, loopback-only network
namespace); with the placeholder written only to `antigravity-cli` the
same launch printed agy's `Authentication required` prompt and failed.
Unit tests: `ah_agents::antigravity` (`app_data_dir_values_follow_agy_option_parsing`,
`app_data_dir_resolves_under_the_home_as_agy_resolves_it`) and
`held_placeholder` (`agy_placeholder_follows_every_app_data_dir_the_arguments_name`,
`agy_app_data_dir_outside_its_home_is_refused`).

Gemini CLI (Q48). `remote_google_login.rs`,
`gemini_google_login_and_api_key_are_served_on_their_own_hosts`: a Gemini
CLI login stored as `import gemini` stores it (recorded `rotating-token`)
is issued the `gemini-google` descriptor; Code Assist requests on
`cloudcode-pa.googleapis.com` carry the access token the proxy refreshed
with Gemini CLI's client id and the unchanged refresh token, never the
placeholder; the token-info lookup of a placeholder is answered (scopes,
client id, a lifetime) and one of another token refused, neither reaching
the simulator; the placeholder refresh is answered with zero placeholder
grants upstream; a Gemini API request on that session, and a Code Assist
request on an API-key session, are refused before upstream; the API key is
presented in `x-goog-api-key` on the Gemini API; the device receives no
token or key. `held_login_remote_launch_e2e.rs`,
`e2e_real_gemini_runs_on_a_proxy_google_login_and_its_refresh_never_reaches_google`
and `e2e_real_gemini_runs_on_a_proxy_api_key_account` run the real Gemini CLI
(`AH_GEMINI_BINARY`, else `PATH`) through `ah agent start` in remote mode
against the simulated Google endpoints, Code Assist and Gemini API
(`llm-api-proxy test-server --agent-type gemini` behind them), with the
client secret read from the installation under test and the relay's
local-tunnel seam. Observed on 2026-10-24 with Gemini CLI 0.64.0 (Nix,
unbundled) and 0.40.1 (Nix, bundled), each run inside a user and network
namespace with only loopback: on the Google login the turn completed; at
start Gemini CLI sent one `POST /tokeninfo`, answered by the proxy, then its
user-info lookup and its Code Assist requests (`loadCodeAssist`,
`listExperiments`, `retrieveUserQuota`, `streamGenerateContent`), all
upstream with the proxy's access token; the proxy refreshed on expiry with
the recorded client; with a placeholder expiring at once it sent one
refresh grant (answered by the proxy, none reached the simulator) before its
token-info lookup, and kept the placeholder refresh token. On the API key
the turn completed with one `streamGenerateContent` on the Gemini API
carrying the proxy host's key. The relay refused only
`play.googleapis.com` (telemetry), which did not keep Gemini CLI from
completing either turn.

The client travels with a pushed login (Q51).
`crates/ah-cli/tests/held_login_custody_e2e.rs`,
`an_agy_login_pushed_from_a_device_is_served_by_the_proxy_host`: `import agy`
on a device records the client from the device's agy (a stand-in binary
embedding a fake secret built at run time), a plain `push` carries it inside
the sealed login, and the proxy host, with no agy installed, serves the
pulled login and refreshes it once with that client; a login pushed from a
device without agy is answered `remote_proxy_google_login_needs_login`
(`oauth_client_unavailable`) with the message naming the missing client and
no grant sent, and after `pull` on the proxy host with agy installed records
the client, the same login is served. Before Q51 the pushed login was never
served and the message said Google had rejected the refresh. The message
itself: `a_login_without_an_oauth_client_is_not_reported_as_a_google_rejection`
(`crates/ah-credentials/src/google_login.rs`) and the `agy-no-client` and
rejection checks of `google_login_failures_and_the_per_host_ca_rule`.

## Decisions

Resolved open questions of this part. The index of every decision
(Q1-Q58) is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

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
  ([§ Serving without custody](#serving-without-custody)).

- **G8. Gemini CLI's Google login through the proxy.** Gemini CLI's
  "Sign in with Google" login was refused by the rotation guard (Q10), had
  no placeholder shape, and `cloudcode-pa.googleapis.com` had no Gemini rule.

  _Resolved (Q48, 2026-10-24):_ served like agy's (Q32), without custody:
  `GoogleLogin::of` reads Gemini CLI's `oauth_creds.json`; the proxy
  refreshes with Gemini CLI's public client id and the installed-app secret
  recorded by `ah credentials add` / `import gemini` from the Gemini CLI
  installed on the proxy host (never committed, although Gemini CLI's
  open-source code carries it); the token goes to `cloudcode-pa` and the
  user-info lookup only, never to the Gemini API. The device's Gemini CLI
  runs with a placeholder `oauth_creds.json` (shape `gemini-google`) and
  the Google login selected in a session-scoped home; the proxy answers its
  token-info check and its refresh of the placeholder on
  `oauth2.googleapis.com` and forwards neither; remote launches remove
  Gemini CLI's endpoint, auth-type and home variables
  ([§ Gemini CLI](#gemini-cli)).

- **A Google login pushed from another device.** The OAuth client was
  recorded only by `add` / `import` on the proxy store, so an agy login
  imported on a device and pushed reached the proxy host without it and was
  never served; the proxy answered `remote_proxy_google_login_needs_login`
  with a message saying Google had rejected a refresh that was never
  attempted.

  _Resolved (Q51, 2026-10-25):_ the client is recorded with the login on
  every store, so it travels inside the sealed login (and a handover); `pull`
  on the proxy store records it from the proxy host's installed agent for a
  servable Google login that has none, never replacing one. The secret is
  still never in source: it is read at run time from the installed agy
  binary or Gemini CLI package. A login without a client keeps the code
  `remote_proxy_google_login_needs_login` and the reason
  `oauth_client_unavailable`, but its message says that no client is
  recorded and no refresh was attempted, names the fix, and the failure is
  not remembered as a rejection
  ([§ Serving without custody](#serving-without-custody)).

  _Rationale._ The client belongs to the login (a refresh token is bound to
  the client it was issued to), and the device that imports the login is the
  one that certainly has the agent installed; the proxy host may not. The
  payload is already what every sync path carries, so recording the client
  there needs no new object, field or flag. The pull-side fallback covers
  logins pushed before this decision or from a device without the agent.
  Keeping the code (rather than adding one) keeps the device's refusal
  classification unchanged; only the message, which is what the operator
  acts on, had to stop pointing at a provider rejection.

- **agy's login under another app data directory** (FC8). The placeholder
  login was written only to `.gemini/antigravity-cli/`, so an agy launched
  with any other `--app_data_dir` (the fleet's launches pass
  `--app_data_dir=antigravity` to share its data with the Antigravity app)
  found no login there — the session home linked the managed home's
  directory of that name — and started its browser sign-in, or would have
  read a login of the device's own kept there.

  _Resolved (Q58, 2026-10-25):_ agy reads its login from
  `$HOME/.gemini/<--app_data_dir>/antigravity-oauth-token` (traced with agy
  1.2.3 to 1.4.7; `GEMINI_DIR` and every agy variable that looked related
  move nothing), so the session-scoped home is rebuilt down to every app
  data directory agy's arguments may select and the placeholder and a fresh
  marker are written in each; the operator's argument is not rewritten, so
  agy's conversations stay in the directory the operator chose. A directory
  out of `HOME` is refused before agy starts, an absolute one is left to
  agy's own refusal. (What agy creates in a named directory the managed
  home does not have yet stays in the session home, an open item of
  [§ What the device's agy sees](#what-the-devices-agy-sees).) Writing into
  the operator's directory itself was
  rejected: it would overwrite or shadow a real login there and leave a
  placeholder behind for non-remote launches
  ([§ What the device's agy sees](#what-the-devices-agy-sees)).
