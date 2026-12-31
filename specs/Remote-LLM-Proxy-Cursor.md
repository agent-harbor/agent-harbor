# Remote LLM Proxy: Cursor Accounts

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: how the proxy serves
> `cursor-cli` accounts (a Cursor user API key, or a Cursor login) while the device's
> `cursor-agent` holds only placeholders, and why the Cursor GUI is not routed. Closes the
> `cursor-cli` part of gap G7 of [Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md#gaps).

_Implementation status:_ ✓ the proxy side (`ah_credentials::cursor_login`: the account
shapes, the API-key exchange and its in-memory token cache;
`llm_api_proxy::remote::injection`: presenting the token, answering the device's exchange
locally), the device launch (`ah-cli` `agent::remote_llm_proxy`, `ah_agents::cursor`), the
GUI refusal, `CURSOR_API_KEY=… ah credentials add cursor`; checked against the real
`cursor-agent` 2026.10.14-941492e (Verification below).

## How `cursor-agent` authenticates

Read from the `cursor-agent` 2026.10.14-941492e bundle (a Node.js 24.5 application:
`index.js` and its chunks, run by its bundled `node` with `--use-system-ca`; module names
below are the bundle's own) and confirmed by the real-binary runs:

- **Every request to `api2.cursor.sh` carries an access token**, a JWT, as
  `Authorization: Bearer`. The CLI reads only the token's `exp` claim (`auth-refresh.ts`
  `isTokenExpiringSoon`: `exp - now < 300`, or not a JWT).
- **An API key** (`--api-key`, `CURSOR_API_KEY`, or the `apiKey` of its credential store) is
  exchanged for that token: `POST https://api2.cursor.sh/auth/exchange_user_api_key`
  (`cursor-config/dist/auth/login.js` `loginWithApiKey`) with the key as
  `Authorization: Bearer`, `Content-Type: application/json` and the body `{}`. A `200`
  carrying both `accessToken` and `refreshToken` is accepted and stored with the key; a
  `403` `sign_in_policy_violation` is a policy refusal, another `4xx` "the provided API key
  is invalid" (exit 1), a `5xx` a network error. The base URL is `CURSOR_API_BASE_URL`,
  else `https://api2.cursor.sh`.
- **The CLI's only "refresh" is a new exchange.** Before a request, when the token is
  within 300 seconds of `exp`, it exchanges the API key again (`auth-refresh.ts`,
  `token-refresh-policy.js`). **It never sends a refresh grant**: no request in the bundle
  presents the stored `refreshToken`, which only marks the store as logged in. A login
  without an API key keeps using its expiring token until the server refuses it, and then
  asks for `cursor-agent login`.
- **A login** (`cursor-agent login`: a browser PKCE flow polled at `GET /auth/poll`) stores
  `accessToken` and `refreshToken`. The Cursor GUI keeps its own login in its
  `state.vscdb` (`cursorAuth/accessToken`, `cursorAuth/refreshToken`), which is what
  `ah credentials import cursor` reads.
- **`CURSOR_AUTH_TOKEN` / `--auth-token`** is an access token used as is, never refreshed
  ("Auth tokens cannot be refreshed automatically").
- **Credential store** (`cli-credentials`): `AGENT_CLI_CREDENTIAL_STORE` selects `file`
  (`$XDG_CONFIG_HOME/cursor/auth.json` on Linux, `~/.cursor/auth.json` on macOS,
  `%APPDATA%\Cursor\auth.json` on Windows, mode `0600`), `memory` (nothing read or
  written), else the default: the macOS Keychain (services `cursor-access-token`,
  `cursor-refresh-token`, `cursor-api-key`, account `cursor-user`), the file elsewhere.
- **Hosts.** `api2.cursor.sh` (the API, the agent run, the exchange); `api3.cursor.sh`
  (metrics); `repo42.cursor.sh` (repository indexing); `cursor.com` (browser login).
  The agent turn is by default HTTP/2: the bidirectional `agent.v1.AgentService/Run`, on
  `api2.cursor.sh` or on the `agentUrl` / `agentnUrl` hosts Cursor's `GetServerConfig` may
  name. With `network.useHttp1ForAgent` in `cli-config.json` (or when the server forces it)
  it is `agent.v1.AgentService/RunSSE` plus `aiserver.v1.BidiService/BidiAppend` on
  `api2.cursor.sh` (`utils/service-urls.ts`); the server can also force HTTP/2
  (`FORCE_ALL_ENABLED`, `FORCE_BIDI_ENABLED`). `--http-version` sets the API client only.
- **Proxy and trust.** Every client honours `HTTPS_PROXY` (`https_proxy`, `HTTP_PROXY`): the
  sign-in and exchange client is undici with a `ProxyAgent`, the agent transport an HTTP/2
  session over a `CONNECT` tunnel or HTTP/1.1 through the same proxy. TLS trusts Node's
  bundled roots, `NODE_EXTRA_CA_CERTS` and, with `--use-system-ca` (which the launcher
  script passes unless `AGENT_CLI_CREDENTIAL_STORE=file`), the system store; the sign-in
  client adds `tls.getCACertificates("default")` and `("system")` explicitly. So the
  per-process `NODE_EXTRA_CA_CERTS` a remote launch sets is enough on every platform.

## API-key accounts (decision Q45)

A `cursor-cli` account storing a user API key (`CURSOR_API_KEY`, `apiKey`, `api_key`,
`cursorAuth.apiKey` or `cursorAuth/apiKey`; a key wins over an access token stored with it,
which is one an earlier exchange returned) is served **without custody**: an API key is
static and shareable.

- **The proxy exchanges the key itself**, with `cursor-agent`'s request shape, at
  `https://api2.cursor.sh/auth/exchange_user_api_key` (overridable only as the other
  credential endpoints are: `serve-remote --route api2.cursor.sh=URL`, with
  `--upstream-ca-cert`). It keeps the access token **in memory**, keyed by the account and
  the SHA-256 of the key (a replaced key starts afresh), and exchanges again with one
  exchange in flight per key when the token is within 300 seconds of its `exp` (the CLI's
  own window; an answer without a readable `exp` is reused for ten minutes) and after an
  upstream `401` answered to the current token (passed on, as Q21). Nothing is written
  back. The capture session exchanges first, so a refused key fails the launch.
- **The token is presented** as `Authorization: Bearer` on `api2.cursor.sh` only, for the
  requests on its allowlist (Q42).
- **The device's exchange is answered by the proxy and never forwarded.** The device's
  `cursor-agent` runs with the remote-mode placeholder `ah-proxy-managed` as its API key.
  Its `POST /auth/exchange_user_api_key` reaches the proxy through the relay like every
  `api2.cursor.sh` request; for a session served a Cursor account the proxy answers it
  itself (after making sure the account can be served now, so a refused key answers its
  own code here too) with `cursor-agent`'s answer shape:

  ```json
  {
    "accessToken": "<unsigned JWT-shaped placeholder, exp one year ahead>",
    "refreshToken": "ah-proxy-managed"
  }
  ```

  The CLI then sends every request with the placeholder token, which the proxy replaces,
  and does not exchange again for a year. An exchange presenting anything but the
  placeholder is refused `403` `remote_proxy_device_api_key_refused` and not forwarded (a
  real key on the device is a copy remote mode should have removed); for a session that is
  not served a Cursor account the exchange is `remote_proxy_path_refused`. No credential
  derived from the proxy host's key ever reaches the device, which is why Q42 refused the
  path before this decision.

## Login accounts (decision Q46)

A `cursor-cli` account storing a Cursor login (an access token, with or without a refresh
token; the GUI's `cursorAuth/*` keys as `import cursor` stores them, or `cursor-agent
login`'s `accessToken`/`refreshToken`) is served **without custody**, whatever kind the
account records:

- Whether Cursor's refresh token rotates is not knowable from the CLI (it never presents
  it) and no refresh grant was observed, so the proxy **does not refresh a Cursor login and
  never presents its refresh token**. With nothing presented that a refresh would
  invalidate, copies elsewhere (the GUI that refreshes its own login, a device that pushed
  it) are not affected by the proxy, and the single-holder machinery
  ([Held logins](Remote-LLM-Proxy-Held-Logins.md)) has nothing to protect. No holder record,
  journal, retirement or tombstone. `ah credentials push` keeps treating the login as
  rotating (`RefreshTokenSemantics::of`), because the GUI does refresh it.
- The stored access token is presented as `Authorization: Bearer` until it is within 300
  seconds of its `exp` (presented as stored when it has none), then refused with
  `remote_proxy_cursor_login_expired`: the operator signs in again and re-imports it on the
  proxy host, or adds an API key, which is the recommended fleet credential.
- The device runs exactly as for an API key: the placeholder key, whose exchange the proxy
  answers.

## What the device's `cursor-agent` runs with

A remote-mode `cursor-cli` launch (`ah agent start --agent cursor-cli`, `ah cursor`):

- `cursor-agent --api-key ah-proxy-managed` and `CURSOR_API_KEY=ah-proxy-managed`; the
  adapter never passes an exported `CURSOR_AUTH_TOKEN` (`--auth-token`) or an endpoint
  override in remote mode, and the launch removes `CURSOR_AUTH_TOKEN`, `CURSOR_API_BASE_URL`,
  `CURSOR_API_ENDPOINT` and `CURSOR_WEBSITE_URL`.
- `AGENT_CLI_CREDENTIAL_STORE=memory`: the device's own Cursor login (file or macOS
  Keychain) is neither read nor overwritten, and the placeholder token is never written
  anywhere. (A placeholder `auth.json` or account is recognised as placeholder material
  and never imported, as a defence in depth.)
- **The agent turn runs over HTTP/1.1.** By default `cursor-agent` runs its turn as an HTTP/2
  bidirectional stream (`agent.v1.AgentService/Run`), whose request side stays open for the
  whole turn; the proxy forwards a request once its body is complete, so the turn stalls
  ("Connection stalled repeatedly", observed with 2026.09.28 before this rule). When Cursor's
  server configuration forces that transport (`FORCE_ALL_ENABLED`, `FORCE_BIDI_ENABLED`), the
  proxy must refuse the `Run` request at once and name the forced transport as the reason, so that
  the turn ends with that reason instead of stalling. ☐ Not implemented. _Design choice,
  2026-12-21._ Over HTTP/2
  Cursor's server configuration may also move the turn to agent hosts of its own
  (`agentUrl`/`agentnUrl` of `GetServerConfig`). With `network.useHttp1ForAgent` (Cursor's
  setting for proxies) the turn is `RunSSE` plus `BidiAppend` on `api2.cursor.sh`, request by
  request. The launch sets it in a **session-scoped configuration directory**
  (`CURSOR_CONFIG_DIR=<relay dir>/cursor-config`, mode `0700`): every entry of the agent's
  configuration directory (`CURSOR_CONFIG_DIR`, else `$XDG_CONFIG_HOME/cursor`, else
  `~/.cursor`) is linked except `auth.json`, and `cli-config.json` is a copy with the setting
  forced on (and `version`, `editor`, `permissions` filled in when missing, since
  `cursor-agent` discards an invalid file). The agent's own `cli-config.json` is never
  changed; changes the agent makes to it during the session stay in the copy. No Cursor
  credential is in the linked entries (the credential store is `auth.json` or the Keychain,
  and the session uses the in-memory one); `mcp-auth.json`, the device's own logins to its
  MCP servers, is linked like the rest, as a direct launch reads it. A linked entry the
  agent writes in place is the agent's own file, written as a direct launch would; one it
  replaces by rename replaces only the link in the session directory.
- `HTTPS_PROXY` (the relay) and `NODE_EXTRA_CA_CERTS` (the proxy CA), as for every Node
  agent. `api2.cursor.sh` is intercepted; `api3.cursor.sh`, `repo42.cursor.sh` and
  `cursor.com` are not (the relay tunnels them from the device, Q8, carrying only the
  placeholder token).
- No capture-session descriptor is needed: the device's shape is the same for both account
  kinds.

## The Cursor GUI (decision Q47)

`ah agent start --agent cursor-gui` runs `cursor -n <dir>`, which hands the new window to
the running Cursor application (an Electron single-instance app) and exits. That
application's network stack, trust store (Chromium's system store, not
`NODE_EXTRA_CA_CERTS`) and login (its own `state.vscdb`, refreshed by the application) are
its own and outlive the launch, so nothing a launch sets (the relay's `HTTPS_PROXY`, the
CA, a placeholder login) reaches the requests the window makes. Remote mode therefore
**refuses** a `cursor-gui` launch, naming why; an operator who wants the GUI lists
`cursor-gui` in `llm-proxy.direct-agents` to launch it directly. `cursor-gui` sessions do
not share `cursor-cli` accounts on the proxy: no GUI session ever opens a capture session.
Routing the GUI would need a separate Cursor instance per session (its own user-data
directory, proxy flags and a placeholder login in its own `state.vscdb`), which is
unverified; it stays an open gap (G7 in the Coverage).

## Failures

| Code                                       | Status                   | When                                                                                                                |
| ------------------------------------------ | ------------------------ | ------------------------------------------------------------------------------------------------------------------- |
| `remote_proxy_cursor_api_key_rejected`     | `502`                    | Cursor answered the proxy's exchange `401`/`403` (revoked, not a user key); remembered until the stored key changes |
| `remote_proxy_cursor_exchange_unavailable` | `503` with `Retry-After` | the exchange failed otherwise (unreachable, `5xx`, no token); retried at most once per 30 seconds per key           |
| `remote_proxy_cursor_login_expired`        | `502`                    | a login's access token is within 300 seconds of `exp`                                                               |
| `remote_proxy_device_api_key_refused`      | `403`                    | a device exchanged a key other than the placeholder                                                                 |

Each refuses the capture session too (when the account was named), so a launch fails
before `cursor-agent` starts; an unnamed session skips to the next Cursor account
(Q33-Q38). Messages name the account, never a key or token.

## Selection and rollover

Cursor accounts are ordinary accounts of the `cursor-cli` agent: proxy-side selection,
affinity, the per-account cap, runtime switching and wait-out (Q33-Q38) apply unchanged. A
`401` to an exchanged token is passed on after a new exchange (not a switch); a `401` to a
login's token is an authentication fault that switches an unnamed session.

## Verification

- `crates/llm-api-proxy/tests/remote_cursor.rs` (the real `serve-remote`, a simulated
  `api2.cursor.sh`, `tests/support/cursor_provider.rs`; test clients as devices):
  `a_cursor_api_key_is_exchanged_on_the_proxy_for_two_devices` (each device's placeholder
  exchange answered with a placeholder pair and never forwarded; two devices' concurrent
  calls over several two-second token lifetimes carry the current exchanged token; the
  proxy's exchanges carry the real key, are at least a token lifetime apart; no placeholder
  reaches Cursor; no key or token reaches a device or the log; an upstream `401` is passed
  on and exchanges again), `a_cursor_login_is_presented_without_custody`,
  `cursor_refusals_are_diagnosed_and_nothing_is_forwarded` (the four codes above and a
  minting path), `unnamed_cursor_sessions_are_spread_over_the_cursor_accounts`,
  `an_unrouted_exchange_is_refused_by_the_outbound_guard` (with `api2.cursor.sh` left
  unrouted, the proxy's own exchange is refused by the test outbound guard before any
  connection, [Remote-LLM-Proxy.md § Key Integration Tests](Remote-LLM-Proxy.md#key-integration-tests)).
  Every `--route` applies to the proxy's own exchange, as to its refreshes.
- Unit tests: `ah_credentials::cursor_login` (the shapes, the expiry margin, redaction),
  `cursor_placeholder_logins_are_recognised`, `refusal_body_carries_the_code`,
  `environment_overrides_scrub_every_credential_and_set_the_placeholder`,
  `remote_mode_follows_q5_and_refuses_unsupported_agents` (the GUI),
  `test_prepare_launch_remote_placeholder_ignores_exported_cursor_credentials`.
- `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`
  `e2e_real_cursor_agent_runs_on_a_proxy_api_key_account` and
  `e2e_real_cursor_agent_runs_on_a_proxy_login_account` run the real `cursor-agent`
  (`AH_CURSOR_BINARY`, else `PATH`; `AH_TEST_REQUIRE_REAL_AGENTS=1` turns a missing binary
  into a failure) through `ah agent start --agent cursor-cli` in remote mode, against the
  simulated `api2.cursor.sh`, which forwards authenticated requests to the
  `llm-api-proxy test-server`'s Cursor protocol. The device's home is temporary, the
  operator's exported `CURSOR_API_KEY` and `CURSOR_AUTH_TOKEN` are fakes that must reach
  nothing, and the relay's test seam (`_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS`) refuses every
  host the proxy does not intercept.

  Observed on 2026-10-24 on Linux with `cursor-agent` 2026.10.14-941492e and 2026.09.28-64d2043
  (both runs pass): the turn completed (`RunSSE` plus `BidiAppend`) with the simulated answer
  printed; the device's `cursor-agent` sent one exchange of the placeholder, answered by the
  proxy; for the API key the proxy sent one exchange with the real key; every one of about 20
  requests that reached the simulated Cursor (`GetMe`, `GetUserPrivacyMode`,
  `GetServerConfig`, `GetDefaultModelForCli`, `GetUsableModels`, `AvailableModels`,
  `ListMarketplaces`, `GetEffectiveUserPlugins`, `GetManagedSkills`, `GetGlobalCommands`,
  `GetTeamAdminSettingsOrEmptyIfNotInTeam`, `RunSSE`, `BidiAppend`) carried the exchanged token
  (or the login's), none the placeholder or the operator's exported key or token, none was
  refused by the allowlist; the relay tunnelled nothing in these runs (an earlier run also
  tried `registry.npmjs.org`, refused by the test seam without effect on the turn); no key,
  token or refresh token was on the device. Before the HTTP/1.1 rule the same runs stalled on
  the HTTP/2 `Run` stream after the same, correctly authenticated, start-up requests.

**Not verified / remaining.** macOS (the in-memory store keeps the Keychain untouched by
design; `NODE_EXTRA_CA_CERTS` is honoured, untested there). A Cursor server configuration that
forces the HTTP/2 agent transport (`FORCE_ALL_ENABLED`, `FORCE_BIDI_ENABLED`) would put the turn
back on a bidirectional stream, possibly on another host. The proxy must refuse it by name (above, ☐),
and a host it does not intercept gets only the placeholder token; serving it needs streaming
request bodies in the proxy. Real Cursor's answers
to an exchange the proxy makes (its headers, its token lifetime) are taken from the CLI's code,
not observed against Cursor.

## Decisions

Resolved open questions of this part. The index of every decision is in
[Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

- **Cursor API keys through the proxy.** `cursor-agent` turns its API key into an access
  token at `/auth/exchange_user_api_key`; forwarded with the proxy's key, that exchange would
  hand the device a credential minted from the proxy host's key, so Q42 refused the path and
  no Cursor API-key account could run through the proxy.

  _Resolved (Q45, 2026-10-24):_ the proxy performs the exchange **itself** on the proxy host,
  with `cursor-agent`'s request shape, keeps the access token in memory (keyed by account and
  key hash), exchanges again 300 seconds before `exp` or after an upstream `401`, single
  flight per key, and presents it on `api2.cursor.sh`'s allowlist. The device's
  `cursor-agent` runs with the remote-mode placeholder as its key in the in-memory store; the
  proxy **answers** the device's exchange of the placeholder locally with a placeholder token
  pair (JWT-shaped, `exp` a year ahead) and never forwards it; an exchange of any other key is
  `remote_proxy_device_api_key_refused`. The path stays off the forwarding allowlist. The
  launch also runs the agent turn over HTTP/1.1 (`network.useHttp1ForAgent` in a
  session-scoped configuration directory), which the proxy forwards request by request.
  Failures are `remote_proxy_cursor_api_key_rejected` and
  `remote_proxy_cursor_exchange_unavailable`.

- **Cursor logins through the proxy.** A Cursor login carries a refresh token, so the
  rotation guard (Q10) refused it; whether Cursor rotates it on refresh is undocumented.

  _Resolved (Q46, 2026-10-24):_ `cursor-agent` 2026.10.14 never sends a refresh grant (its
  only refresh is a new API-key exchange), so the rotation question does not arise for the
  CLI. The proxy serves a Cursor login **without custody**, presenting its stored access token
  until 300 seconds before `exp` and then refusing it with
  `remote_proxy_cursor_login_expired`; it never refreshes it and never presents the refresh
  token, so it cannot trip reuse detection for another copy. A held-login shape is not
  defined for Cursor: there is no refresh to single-source. `push` keeps the login rotating,
  because the GUI refreshes it.

- **The Cursor GUI.** A `cursor` (GUI) launch found no account, because Cursor logins are
  stored as `cursor-cli` accounts and the proxy matches an account's agent exactly.

  _Resolved (Q47, 2026-10-24):_ the GUI's requests come from the running Cursor application,
  whose network, trust and login a launch cannot scope, so remote mode **refuses** a
  `cursor-gui` launch (`direct-agents` launches it directly), and `cursor-gui` sessions do not
  share `cursor-cli` accounts on the proxy: sharing would serve no request. Routing the GUI
  (a per-session Cursor instance with its own user-data directory, proxy and login) is an open
  gap.
