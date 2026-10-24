# Remote LLM Proxy: Placeholder Logins on the Device

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: what a device's agent runs with when the proxy host
> holds its login ([Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md)), and how the agent's own refresh is
> answered without reaching the provider.

## What the device's agent sees

A remote-mode launch whose capture session selects a held account receives,
in the capture-session `201` answer, a `placeholder` descriptor with the
login's non-secret shape (`{"shape": "codex-chatgpt", "plan_type": "plus",
"account_id": "…"}` or `{"shape": "grok-oidc", "issuer": "https://auth.x.ai",
"client_id": "…"}`); the device checks it (the shape matches the agent, the
issuer is `https://auth.x.ai`, every value a short plain identifier) before
writing anything. The adapter is given no API key, and `ah` writes a
placeholder login in the agent's own format into a **session-scoped**
configuration directory, never into the agent's own configuration directory
in the persistent AH-managed home, whose lineage the device keeps for its
own non-remote launches. The directory (`held-login-<id>`, mode `0700`)
lives under `.agent-harbor/held-login/` of the agent's isolated session
home, because Codex refuses to set up its helper commands (the `apply_patch`
alias) for a `CODEX_HOME` under the system temporary directory
(`codex-rs/arg0/src/lib.rs`), where the relay directory usually is; it
links every other entry of the agent's own configuration directory, so
settings, skills and session history stay the usual ones, and directories
of sessions older than a week are removed by later launches. (A launch in
the caller's own home uses the relay directory instead.) The agent's
credential variables are removed rather than set to the placeholder,
because Codex prefers `CODEX_API_KEY` over `auth.json` and an API-key
placeholder would send it to `api.openai.com` instead of the ChatGPT
backend:

- **Codex** (`CODEX_HOME/auth.json`): `auth_mode` `chatgpt`,
  `OPENAI_API_KEY` `null`, `tokens.refresh_token` `ah-proxy-managed`,
  `tokens.account_id` the held login's ChatGPT account id from the
  descriptor (`ah-proxy-managed` when the held login records none),
  `last_refresh` the launch time, and `id_token` and `access_token` unsigned
  JWT-shaped placeholders (header `{"alg":"none"}`, a non-empty literal
  signature segment) whose payload has `exp` one year ahead and, in the id
  token, the `chatgpt_plan_type` and `chatgpt_account_id` from the
  descriptor and no e-mail or user id. Codex parses these claims without
  verifying a signature, and refreshes only when the access token's `exp` is
  within five minutes, so it never refreshes proactively during a session.
  The account id must be the held login's: before a model request Codex
  0.154 and later look it up in the backend's account list (`GET
/backend-api/wham/accounts/check`, workspace routing discovery,
  `codex-rs/app-server/src/request_processors/account_processor/workspace_routing.rs`),
  which the backend answers for the held login, and fail with "selected
  workspace missing from routing discovery" for any other id. It is a
  workspace identifier, not a credential, and the proxy sends it upstream as
  `ChatGPT-Account-ID` anyway. The proxy replaces `Authorization` and
  `ChatGPT-Account-ID` on every request, as it does today.
- **Grok** (`GROK_HOME/auth.json`): one `https://auth.x.ai::<client-id>`
  entry with `auth_mode` `oidc`, `key` an unsigned JWT-shaped placeholder,
  `refresh_token` `ah-proxy-managed`, `expires_at` one year ahead,
  `create_time` the launch time, `oidc_issuer` / `oidc_client_id` from the
  descriptor, and `user_id` `ah-proxy-managed` (Q27: grok 1.0.52 refuses an
  entry without `user_id` and then reports "Not signed in"; it sends the
  value nowhere, so a placeholder suffices). grok uses only the entry keyed
  by its own client id (`b1a00492-073a-47ea-816f-4c329264a828` for the
  default `grok login` of grok 1.0.52, observed in its device-code request
  to a simulated issuer); a held login carries it, since that login was made
  by grok.
- **Claude Code** (decision Q40, `.credentials.json` of the session-scoped
  directory, which `CLAUDE_SECURESTORAGE_CONFIG_DIR` names): a
  `claudeAiOauth` with an unsigned JWT-shaped `accessToken`,
  `refreshToken` `ah-proxy-managed`, `expiresAt` one year ahead in
  milliseconds, and the held login's `scopes`, `subscriptionType` and
  `rateLimitTier` from the descriptor (`{"shape": "claude-ai-oauth",
"scopes": […], "subscription_type": "max", "rate_limit_tier": "…"}`;
  scopes are short `[A-Za-z0-9:._-]` names, the plan fields plain
  identifiers). The variable moves only Claude Code's login store, so
  nothing else is linked into the directory: its configuration, settings
  and transcripts stay in the managed home. On macOS Claude Code first tries
  the Keychain item `Claude Code-credentials-<hash of the directory>`, which
  no other login uses, and then reads the file; a refresh it makes there
  stores the (secret-free) placeholder answer in that item. Besides the
  credential variables the launch removes `CLAUDE_CODE_CUSTOM_OAUTH_URL`,
  `CLAUDE_CODE_OAUTH_CLIENT_ID`, `CLAUDE_CODE_OAUTH_SCOPES`,
  `CLAUDE_CODE_OAUTH_REFRESH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR`
  and `CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR`.
- **The placeholder is never imported.** The managed-home re-import and the
  host-credential import treat a login whose refresh token is
  `ah-proxy-managed` as placeholder material, as they already treat a
  placeholder API key.

**The agent's own refresh never reaches the provider.** Both agents still
refresh after a `401`, and a future version could refresh earlier. The
remote proxy therefore intercepts the agents' token endpoint hosts,
`auth.openai.com` and `auth.x.ai` (and `oauth2.googleapis.com` for agy's
Google login, [Google OAuth logins](Remote-LLM-Proxy-Google-Logins.md),
`authapi.ampcode.com` for Amp, and `platform.claude.com` for Claude Code,
Q40; the last three are session-scoped: the relay forwards them only for a
session whose placeholder needs them): they join the intercepted host set (so
the device relay forwards them to the proxy instead of tunnelling them
directly, and they join the CA's name constraints, Q26). On those hosts the
proxy:

- answers a refresh grant (`grant_type` `refresh_token`, JSON or
  form-encoded, on any path) whose refresh token is the placeholder itself,
  never forwarding it: it waits for a refresh of the session's held account
  that is in flight, then returns `200` `{"access_token": <new placeholder>,
"refresh_token": "ah-proxy-managed", "token_type": "Bearer",
"expires_in": <one year>}` (no `id_token`, which Codex keeps when absent;
  for a Claude login also `"scope"`, the held login's scopes, which Claude
  Code stores as its login's scopes, Q40).
  When the held account needs a login it answers `502` with the code of
  [§ Failure behaviour of held logins](Remote-LLM-Proxy-Held-Logins.md#failure-behaviour-of-held-logins) instead, never `400 invalid_grant`, because Codex
  caches an `invalid_grant` as a permanent failure and grok clears its
  credentials on one;
- refuses a refresh grant carrying any other refresh token with `403`
  `remote_proxy_device_refresh_token_refused`, without forwarding it: a real
  refresh token on a device is a copy that should have been retired, and the
  log entry names the device and account;
- answers `GET` of the issuer's OpenID discovery document and JWKS by
  fetching them from the issuer (or its `--route`) itself, without any
  header of the agent's (they carry no credential), rewriting a
  `token_endpoint` or `jwks_uri` that names another host to the same path on
  the issuer host, so the refresh stays on an intercepted host;
- refuses everything else (authorization, device-code and revocation
  requests) with `403` `remote_proxy_auth_host_refused`. A login is never
  performed through the proxy; it is performed on the proxy host.

**After an upstream `401`** (Q21): Codex's recovery first reloads
`auth.json`, finds it unchanged, and retries the request; that retry
already carries the refreshed token. Only a second `401` makes it send the
placeholder refresh grant. grok 1.0.52 re-reads its login, finds an
unexpired token and retries with it ("adopting instead of consuming RT"),
without any request to `auth.x.ai`. Either way the retry is injected with
the token the proxy's refresh committed. Both agents send their refresh
grant otherwise only when the placeholder falls inside their refresh window
(Codex five minutes, grok 300 seconds before expiry), which a one-year
placeholder does not during a session; grok then also fetches the issuer's
discovery document. All of this was observed with the real CLIs
(Verification 7).

## Rationale: how the agents refresh

Read from source at Codex revision `a9b0815167` (paths under
`third-party/codex/codex-rs/`):

- **Endpoint.** `login/src/auth/manager.rs`: `REFRESH_TOKEN_URL =
"https://auth.openai.com/oauth/token"`, overridable only by
  `CODEX_REFRESH_TOKEN_URL_OVERRIDE` (`refresh_token_endpoint`); no base-URL
  setting moves it. `request_chatgpt_token_refresh` posts JSON
  `{client_id, grant_type, refresh_token}` (`login/src/oauth/client.rs`,
  `OAuthClient::refresh`); `persist_tokens` stores only the returned fields
  and sets `last_refresh`.
- **Trigger.** `AuthManager::should_refresh_proactively`: the access
  token's JWT `exp` within `CHATGPT_ACCESS_TOKEN_REFRESH_WINDOW_MINUTES` (5);
  only when it has no parseable `exp`, `last_refresh` older than
  `TOKEN_REFRESH_INTERVAL` (8 days). The id token's `exp` is not used.
- **On `401`.** `UnauthorizedRecovery` (manager.rs): `Reload` (re-read
  `auth.json`, only when `tokens.account_id` matches, so the placeholder
  carries one), retry, then `RefreshToken`, retry, then the error. Callers in
  `core/src/client.rs`, `handle_unauthorized`.
- **Failures.** `classify_refresh_token_failure`: `refresh_token_expired`,
  `refresh_token_reused`, `refresh_token_invalidated`, else `Other`; a `401`,
  a non-`Other` reason or `400 invalid_grant` is permanent and is cached
  against the auth snapshot; other statuses are transient.
- **Parsing.** `login/src/token_data.rs`, `decode_jwt_payload`: three
  non-empty segments, payload base64url JSON, no signature check. An
  unparseable `id_token` makes `auth.json` fail to load, which Codex treats
  as signed out.
- **Precedence.** `load_auth`: `CODEX_API_KEY` from the environment wins over
  `auth.json`.
- **Logout.** `logout_with_revoke` revokes the refresh token
  (`login/src/auth/revoke.rs`).

Grok has no source in the workspace: grok 1.0.52 is a stripped,
closed-source binary. What follows comes from the `file.rs:line` tracing
labels and documentation embedded in it (crate `xai-grok-login`) and from
[3rd-Party-Agents/Grok-Build.md](3rd-Party-Agents/Grok-Build.md); the
real-binary checks in § Verification confirm what the design relies on:

- **Endpoint.** Issuer `https://auth.x.ai`; the token endpoint is discovered
  from `{issuer}/.well-known/openid-configuration` (`oidc/protocol.rs`);
  overridable by `GROK_OAUTH2_ISSUER` / `GROK_OIDC_ISSUER`. The default
  `grok login` is the OAuth2 flow at `auth.x.ai` with client id
  `b1a00492-073a-47ea-816f-4c329264a828` (observed in its device-code
  request; overridable by `GROK_OAUTH2_CLIENT_ID`), stored as an
  `https://auth.x.ai::<client-id>` entry with `auth_mode` `oidc` and the
  fields `key`, `refresh_token`, `expires_at`, `create_time`, `user_id`
  (required), `email`, `oidc_issuer` and `oidc_client_id`. The proxy uses
  the stored entry's `oidc_client_id`.
- **Trigger.** A background task refreshes at `expires_at` minus
  `GROK_AUTH_EARLY_INVALIDATION_SECS` (default 300; `manager.rs`,
  `start_proactive_refresh`); on a `401` it re-reads its login and retries
  (`recovery.rs`), refreshing only when the stored token is expired or
  inside that window (observed, Verification 7). No evidence that the JWT
  `exp` drives refresh.
- **Rotation.** Built for single-use refresh tokens: it re-reads
  `auth.json` under `auth.json.lock` before refreshing and adopts a sibling's
  token (`refresh/oidc_refresher.rs`, `manager/refresh_chain.rs`: "returning
  transient to avoid refresh token reuse"); after a permanent failure it
  clears the stored login (`manager.rs`, "cleared credentials after permanent
  refresh failure").

Claude Code (decision Q40) is a Bun-compiled binary with its JavaScript
bundle embedded as text; what follows was read from Claude Code 2.1.300's
bundle and checked with the real binary (Verification 7):

- **Endpoint.** `TOKEN_URL` `https://platform.claude.com/v1/oauth/token`
  (since at least 2.1.77), overridable only by `CLAUDE_CODE_CUSTOM_OAUTH_URL`
  from a compiled-in list of Anthropic hosts, which the launch removes. The
  grant is JSON `{grant_type, refresh_token, client_id, scope}` with client
  id `9d1c250a-e61b-44d9-88ed-5944d1962f5e` (or
  `CLAUDE_CODE_OAUTH_CLIENT_ID`, also removed) and the login's scopes.
- **Answer.** `access_token`, `expires_in` (stored as `expiresAt = now +
expires_in` in milliseconds), `scope` (stored as `scopes`), and
  `refresh_token`, kept from the old login only when absent.
- **Trigger.** `expiresAt` at most five minutes away (`now + 300000 >=
expiresAt`), and after a `401` (it first re-reads its store in case
  another process refreshed, then refreshes).
- **Precedence.** `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_API_KEY` (in `--print`)
  and `CLAUDE_CODE_OAUTH_TOKEN` (a setup token: inference scope only, no
  plan, no refresh) win over the stored login.
- **Store.** `.credentials.json` (`claudeAiOauth`, beside `mcpOAuth`) of
  `CLAUDE_SECURESTORAGE_CONFIG_DIR`, else `CLAUDE_CONFIG_DIR`, else
  `~/.claude`; on macOS the Keychain item `Claude Code-credentials` (suffixed
  `-<8 hex of the SHA-256 of that directory>` when either variable is set)
  with the file as its fallback (`keychain-with-plaintext-fallback`).

## Verification

Numbered as in [Remote-LLM-Proxy-Held-Logins.md § Verification](Remote-LLM-Proxy-Held-Logins.md#verification), whose
simulated providers these tests share.

- ✓ **5. The agent's own refresh never reaches the provider.** With the
  device's placeholder, a forced `401` makes the agent send its refresh
  grant; the proxy answers it, the simulator's token endpoint receives no
  request carrying the placeholder, and a refresh grant with a
  non-placeholder token is refused with
  `remote_proxy_device_refresh_token_refused` and not forwarded.
  Authorization, device-code and revocation requests to the auth hosts get
  `remote_proxy_auth_host_refused`, a held login that needs a login answers
  the placeholder refresh with its `502` code, and grok's discovery is
  answered with its token endpoint on `auth.x.ai`. On the device, the
  launch writes the placeholder into a session-scoped directory, removes
  every credential variable, and leaves no real token in any file
  (followed through the directory's links), the environment or the argv.
- ✓ **7. Real binaries against the simulated provider.** Codex CLI and grok
  CLI launched in remote mode (`ah agent start`) with a held account: each
  starts with the placeholder (Codex in ChatGPT mode, reaching the
  simulated `chatgpt.com/backend-api/codex`), completes requests across
  several proxy-side refreshes, recovers from forced upstream `401`s
  through its own recovery path, and never refreshes proactively with the
  one-year placeholder. A second launch with a placeholder inside the
  agent's refresh window (the test seam
  `_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS`) drives the agent's own refresh
  grant, which the proxy answers; the agent stores the one-year answer and
  keeps its login. Grok's check also settled Q27. When a binary is absent
  (`AH_CODEX_BINARY` / `AH_GROK_BINARY`, else `PATH`; grok older than 1.0
  counts as absent) the test skips with a message naming it, and
  `AH_TEST_REQUIRE_REAL_AGENTS=1` makes that a failure. Observed on
  2026-10-22 with Codex 0.162.1 and 0.154.0 and grok 1.0.52: Codex's two
  `401`s were followed by one `POST auth.openai.com/oauth/token` answered by
  the proxy and a served retry; grok recovered from three `401`s without
  contacting `auth.x.ai`, and with the near-expiry placeholder sent one
  discovery `GET` and one grant, both answered. Codex's only connection
  outside the intercepted hosts was its metrics export to `ab.chatgpt.com`,
  which the relay tunnels directly; the test turns Codex analytics off in
  the device's Codex configuration so that it reaches no real host, and
  fails if the relay tunnels any connection of either agent directly.

  Claude Code (Q40), observed on 2026-10-24 with Claude Code 2.1.300
  (`AH_CLAUDE_BINARY`, else `claude` on `PATH`; older than 2.1 counts as
  absent), the simulated Anthropic API forwarding `POST /v1/messages` to
  `llm-api-proxy test-server --agent-type claude`, and the relay's
  local-tunnel seam: on the held login Claude Code ran in subscription mode
  (its `GET /api/oauth/profile` and `GET /v1/mcp_servers` carried the
  proxy's access token); the forced `401` on `/v1/messages` was followed by
  one `POST platform.claude.com/v1/oauth/token` with the placeholder,
  answered by the proxy, and a served retry; with a placeholder inside its
  five-minute window it refreshed once before its first request and stored
  the one-year answer with the login's scopes. The provider's token
  endpoint saw only the proxy's own grants, and no host was tunnelled
  around the proxy. On an API key and on a setup token the device's Claude
  Code ran in API-key mode with the placeholder key and never refreshed.

## Decisions

Resolved open questions of this part. The index of every decision
(Q1-Q32) is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

- **What the device's agent sees.**

  _Resolved (Q20):_ a placeholder login in the agent's own format, with a
  far-future expiry so the agent never refreshes proactively, and a
  placeholder refresh token that the proxy answers itself: the agent's token
  endpoint host (`auth.openai.com` for Codex, `auth.x.ai` for Grok) is
  intercepted by the remote proxy, and a refresh grant carrying the
  placeholder is answered with a new placeholder and never forwarded
  ([§ What the device's agent sees](#what-the-devices-agent-sees)).

  _Amended (2026-10-22, real-binary check):_ the Codex placeholder carries
  the held login's ChatGPT account id (in the descriptor's `account_id`),
  because Codex's workspace routing discovery fails for any account id the
  backend does not list for the held login; the placeholder is written under
  the agent's session home rather than the system temporary directory, so
  Codex keeps its helper commands.

- **Grok placeholder shape.**

  _Resolved (Q27), confirmed by the real-binary test:_ grok 1.0.52 refuses
  an entry without `user_id` (serde "missing field `user_id`", then "Not
  signed in") and needs no other principal field (`principal_type`,
  `principal_id`, `team_id`). It sends `user_id` nowhere, so the placeholder
  carries `user_id` `ah-proxy-managed` rather than the held login's
  principal, and still no `email` or name.
