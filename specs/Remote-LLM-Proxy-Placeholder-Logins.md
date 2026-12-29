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
of sessions older than a week are removed by later launches. Codex keys
the trust of a hook by the path of the file declaring it, so the linked
`hooks.json` and `config.toml` would make every hook the user trusted "new"
and an interactive Codex would open "Hooks need review" at start; the
user's trust is carried into the directory instead (decision Q101; for an
ACP client's bridged Codex, decision Q127). (A launch in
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
- **Claude Code** (decision Q40, `.credentials.json` of the secure-storage
  directory `CLAUDE_SECURESTORAGE_CONFIG_DIR` names, one per placeholder
  shape rather than per session, decision Q43): a
  `claudeAiOauth` with an unsigned JWT-shaped `accessToken`,
  `refreshToken` `ah-proxy-managed`, `expiresAt` one year ahead in
  milliseconds, and the held login's `scopes`, `subscriptionType` and
  `rateLimitTier` from the descriptor (`{"shape": "claude-ai-oauth",
"scopes": […], "subscription_type": "max", "rate_limit_tier": "…"}`;
  scopes are short `[A-Za-z0-9:._-]` names, the plan fields plain
  identifiers). The variable moves only Claude Code's login store, so
  nothing else is linked into the directory: its configuration, settings
  and transcripts stay in the managed home. On macOS Claude Code first tries
  the Keychain item `Claude Code-credentials-<first 8 hex of the
  directory's SHA-256>`, which no other login uses, and then reads the file;
  a refresh it makes there stores the (secret-free) placeholder answer in
  that item. The directory is therefore stable: `claude-login-<first 16 hex
  of the SHA-256 of the descriptor's JSON>` under
  `.agent-harbor/held-login/` of the session `HOME`, reused by every
  session with the same descriptor, with the placeholder file replaced
  atomically (a new file renamed over it) at each launch and nothing else in
  it, so the Keychain gains one item per placeholder shape, not one per
  session (Q43). A launch in the caller's own home (no session `HOME`) still
  uses its relay directory. Besides the credential variables the launch
  removes `CLAUDE_CODE_CUSTOM_OAUTH_URL`, `CLAUDE_CODE_OAUTH_CLIENT_ID`,
  `CLAUDE_CODE_OAUTH_SCOPES`, `CLAUDE_CODE_OAUTH_REFRESH_TOKEN`,
  `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR` and
  `CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR`, and, like every remote-mode Claude
  Code launch, its provider, endpoint and transport variables (Q44:
  `CLAUDE_CODE_USE_*`, `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_API_BASE_URL`,
  `ANTHROPIC_UNIX_SOCKET`, the third-party providers' base URLs and keys,
  Claude Code's own proxy variables, the gateway, session and host-supplied
  credentials, workload identity federation). An `apiKeyHelper` in the
  user's, the project's or the local settings would outrank the stored
  login (Claude Code 2.1.300 drops the stored login whenever a helper is
  configured), so the launch passes `{"apiKeyHelper": ""}` in its
  process-only `--settings`, which Claude Code reads as no helper (Q44).
- **Claude Code on a static subscription token** (decision Q99): a minted
  setup token (or a stored key with the `sk-ant-oat` prefix) is presented
  without custody, like an API key, but the `201` answer carries
  `{"shape": "claude-oauth-token"}` (no other field). The device's Claude
  Code then runs with the placeholder `ah-proxy-managed` in
  `CLAUDE_CODE_OAUTH_TOKEN` instead of `ANTHROPIC_AUTH_TOKEN`: every other
  credential variable is removed (the held-login removals above included),
  the launch passes `{"apiKeyHelper": ""}` as for a held login, and nothing
  is written to any home, so a launch with the caller's own HOME leaves the
  user's `~/.claude` untouched. Claude Code 2.1.300 takes that variable as a
  claude.ai bearer without a refresh token: it runs in subscription mode
  as the setup token itself would, sends the OAuth beta, never refreshes
  and contacts no token host. With the placeholder in `ANTHROPIC_AUTH_TOKEN`
  it labelled the session "API Usage Billing" and, finding the user's own
  claude.ai login beside it, showed "claude.ai connectors are disabled
  because ANTHROPIC_API_KEY or another auth source is set and takes
  precedence over your claude.ai login". With the placeholder token the
  banner names the plan Claude Code knows for the token: none for a setup
  token, so "Claude API", exactly as with the setup token exported
  directly. The token's scopes are Claude Code's default for the variable
  (`user:inference`), so it loads no claude.ai connectors (a setup token
  is not granted `user:mcp_servers`) and shows no notice about them; a
  subscription login whose connectors should load is held instead
  (`claude-ai-oauth` above). An Anthropic API-key account gets no
  descriptor: its session bills as API usage, and the API-key mode label is
  correct for it.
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
  around the proxy. On an API key the device's Claude Code ran in API-key
  mode with the placeholder key and never refreshed; on a setup token it
  ran in API-key mode too until Q99 (2026-10-28), and since then in
  subscription mode on the placeholder `CLAUDE_CODE_OAUTH_TOKEN`, its model
  requests reaching the simulated API with the setup token as the bearer.
  The real TUI on the caller's HOME (a scratch one with a claude.ai login
  carrying `user:mcp_servers`) shows "Claude API" and no connectors notice
  on the setup token, and "API Usage Billing" on an API key
  (`real_claude_tui_on_a_proxy_setup_token_shows_a_subscription_session`).
  Since Q43 and Q44 the held-login run also launches with an
  `apiKeyHelper` in the working directory's local settings and with
  `ANTHROPIC_UNIX_SOCKET`, `CLAUDE_CODE_USE_BEDROCK` and an unreachable
  `ANTHROPIC_BASE_URL` exported, and still refreshes its placeholder login
  and completes its turns; every launch on the same descriptor uses the one
  `claude-login-*` directory. The macOS run makes two sessions and checks
  that the `security` stand-in saw one `Claude Code-credentials-*` item
  name for both, never the operator's item without a suffix (written, not yet run
  on a Mac).

## Decisions

Resolved open questions of this part. The index of every decision
is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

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

- **Keychain items of Claude Code's placeholder login on macOS.** Claude
  Code names the Keychain item it stores a refreshed login in after its
  secure-storage directory (`Claude Code-credentials-<first 8 hex of the
SHA-256 of CLAUDE_SECURESTORAGE_CONFIG_DIR>`; Claude Code 2.1.300, darwin
  build). With a directory per session (Q40), every session whose Claude
  Code refreshed its placeholder on a Mac left one more item behind.

  _Resolved (Q43, 2026-10-24):_ the directory is stable per placeholder
  shape (`claude-login-<first 16 hex of the SHA-256 of the descriptor's
JSON>` under the session `HOME`'s `.agent-harbor/held-login/`), so the
  item name is too: one item per shape, however many sessions. Sessions
  on the same shape share the directory. That is safe because the
  placeholder carries no secret and no account name, its content apart from
  its timestamps is the descriptor itself, and the launch replaces the file
  atomically (sessions read the old or the new placeholder, both valid). A
  directory that is a symbolic link or belongs to another user is refused,
  and a wider mode is narrowed to `0700`. The stale-session sweep leaves
  these directories alone. Rejected: deleting the session's item at session
  end through `security delete-generic-password`. That depends on cleanup
  running (a crashed session leaks its item anyway), and it relies on
  recomputing Claude Code's hash, which can change between releases. A
  wrongly computed name could also delete an item Agent Harbor does not own;
  Agent Harbor never modifies the Keychain (Q40).

- **Claude Code's routing variables and settings-level credential helpers
  in remote mode.** Claude Code 2.1.300 reads several variables that take
  its requests away from `api.anthropic.com` through the relay or replace
  its login. `ANTHROPIC_UNIX_SOCKET` sends every API request over a Unix
  socket and makes Claude Code ignore its stored login. The
  `CLAUDE_CODE_USE_*` providers (Bedrock, Vertex, Foundry, the gateway
  login, Mantle, Anthropic on AWS or Google Cloud) bring their own hosts and
  credentials. `ANTHROPIC_BASE_URL` and `CLAUDE_CODE_API_BASE_URL` set
  other endpoints, and `CLAUDE_CODE_HTTP(S)_PROXY` overrides the relay's
  `HTTPS_PROXY`. Some variables supply credentials:
  `CLAUDE_CODE_SESSION_ACCESS_TOKEN` (a cloud session's ingress token),
  `CLAUDE_CODE_HOST_AUTH_ENV_VAR` (names a variable holding a host-supplied
  credential), and workload identity federation, which Claude Code prefers
  to the claude.ai login. In settings, an `apiKeyHelper` outranks the stored
  claude.ai login.

  _Resolved (Q44, 2026-10-24):_ every remote-mode Claude Code launch removes
  those variables, together with the third-party providers' base URLs and
  keys, the gateway, WebSocket and session-ingress tokens, the host
  credentials file, the trusted-device and bridge tokens and the background
  auth snapshot (`CLAUDE_REMOTE_ROUTING_REMOVALS` in
  `ah_cli::agent::remote_llm_proxy`). None of them is needed in remote mode,
  and removing one never hands the device a credential. A launch on a held
  login also passes `{"apiKeyHelper": ""}` in Claude Code's process-only
  `--settings`. Flag settings outrank the user, project and local settings,
  and Claude Code treats an empty helper as none (checked with Claude Code
  2.1.300: a user-settings helper otherwise replaced the placeholder
  login's bearer). Nothing is written to a settings file. A managed (policy)
  helper still wins. Its credential never reaches the provider, because the
  proxy replaces every account-bound header, so the only effect is that
  Claude Code runs in API-key mode instead of on the subscription login.
  The remaining settings-level helpers (`awsAuthRefresh`,
  `awsCredentialExport`, `gcpAuthRefresh`) serve the third-party providers,
  which the removed variables switch off. The rule for the next case is in
  [Remote-LLM-Proxy-Launch.md](Remote-LLM-Proxy-Launch.md#settings-that-would-take-the-session-off-the-proxy)
  (☐ planned): a settings file's `env`
  table (user, project or local settings) sets variables in Claude Code's
  own process after the launch removed them, so it can still bring one of
  them back. That takes the session off the proxy or off the placeholder
  login (a failed or a non-subscription session); it presents no proxy
  credential to the device. Rejected: `--bare`. It also skips
  hooks, plugins and `CLAUDE.md`, and it ignores the stored login.

- **How a static Claude subscription token is presented on the device.**

  _Question:_ a setup-token account is static, so the proxy presents it
  without custody, and the device's Claude Code got the remote-mode
  placeholder in `ANTHROPIC_AUTH_TOKEN` (HL15 moved it there from
  `ANTHROPIC_API_KEY`, whose unapproved value makes an interactive Claude
  Code ask "Do you want to use this API key?"). Claude Code 2.1.300 treats
  `ANTHROPIC_AUTH_TOKEN` as a third-party API credential: not a claude.ai
  subscriber, so the banner reads "API Usage Billing", and when it also
  finds a claude.ai login with `user:mcp_servers` (the user's own, with the
  caller's HOME) it warns that the claude.ai connectors are disabled because
  another auth source takes precedence. The session is a subscription
  session all the same.

  _Resolved (Q99, 2026-10-28):_ the proxy describes such an account as
  `claude-oauth-token`, and the device presents the placeholder as the
  subscription token it stands for, in `CLAUDE_CODE_OAUTH_TOKEN` (read from
  the bundle of Claude Code 2.1.300: the variable yields a login with no
  refresh token, `scopes` from `CLAUDE_CODE_OAUTH_SCOPES` else
  `user:inference`, and the subscriber checks pass; `ANTHROPIC_AUTH_TOKEN`
  and an `apiKeyHelper` outrank it, so both are removed). Environment only:
  no file, so the caller's own HOME is never written. Rejected: a
  placeholder `.credentials.json` (the held-login design) for a setup token.
  Its refresh token would make Claude Code refresh at
  `platform.claude.com` after a `401`, a host the proxy intercepts only for
  held logins, and nothing would answer it. Also rejected: claiming
  `user:mcp_servers` or a plan in `CLAUDE_CODE_OAUTH_SCOPES` /
  `CLAUDE_CODE_SUBSCRIPTION_TYPE`, which the setup token does not have.
  Claude Code would then fetch connectors the account cannot list, and the
  banner would name a plan nobody recorded. An API-key account keeps
  `ANTHROPIC_AUTH_TOKEN`, because it is billed as API usage. Compatibility:
  a device older than this decision cannot read the new shape and fails the
  capture session, so the fleet updates devices before (or with) the proxy
  host.

- **The user's Codex hooks in the session-scoped directory.** Codex 0.154
  and later run a hook the user (not an administrator) configured only when
  `hooks.state."<source>:<event>:<group>:<handler>".trusted_hash` in the
  user's or the session-flags layer equals the hook's identity hash, and
  `<source>` is the absolute path of the file declaring the hook,
  `$CODEX_HOME/hooks.json` or `$CODEX_HOME/config.toml`
  (`codex-rs/hooks/src/engine/discovery.rs`, `hook_key` in
  `codex-rs/hooks/src/lib.rs`). In `held-login-<id>/` the linked files are
  new paths, so every hook the user had trusted came up as new: Codex 0.165
  opened "Hooks need review / N hooks are new or changed" at the start of
  every interactive held-login session, and a non-interactive one skipped
  the hooks. Answering the review would have written trust for the
  throwaway path through the link into the user's real `config.toml`.

  _Resolved (Q101, 2026-10-29):_ the launch reads the `hooks.state` table of
  the linked `config.toml` and re-keys each entry whose source is
  `config.toml` or `hooks.json` directly in the prepared configuration
  directory or in the user's own `~/.codex` onto the same file in
  `held-login-<id>/`, with its value (the recorded hash) unchanged. The
  entries travel to Codex in its session-flags layer, merged into the one
  `-c hooks={…}` override the launch already carries (a second one would
  replace Agent Harbor's own hooks and their trust, because Codex replaces
  the value at an override's path), or as `-c hooks={state={…}}` when there
  is none. Nothing is written. The protection stays Codex's: a hook runs
  only when its identity is exactly the one the user trusted, a hook the
  user never trusted or changed since still needs review, and a
  repository's hooks (the project layer, keyed by their own path) are never
  re-keyed. The same carry applies when an isolated session home copies the
  user's `config.toml` (`specs/3rd-Party-Agents/Codex.md` § "Hook trust
  follows a relocated `CODEX_HOME`"). Rejected:
  `--dangerously-bypass-hook-trust`, which would also run hooks nobody
  reviewed; copying the user's trust into `config.toml`, which is the
  user's file (and, in this directory, a link to it); and linking the
  directory's configuration under its original path, which Codex cannot do
  because it reads both the login and the configuration from one
  `CODEX_HOME`. ~~An ACP client's bridged Codex (decision Q96) is launched by
  the client with arguments of its own and is not covered.~~ _Superseded by
  Q127 (2026-11-25): the bridged Codex is covered, through the bridge's own
  configuration channel._

- **The user's Codex hooks behind an ACP client's `codex-acp`.** An ACP
  client whose agent is Codex bridged through `codex-acp` (decision Q96) on
  a held login runs that Codex in `held-login-<id>/` too, so every hook the
  user trusted was new there as well, and Q101 excluded it: the bridge's
  command line is the client's `--acp-agent-cmd`, which Agent Harbor does
  not rewrite. A local ACP launch of `codex-acp` with an isolated session
  home had the same gap, because its `.codex` holds a copy of the user's
  `config.toml`. The current bridge, `@agentclientprotocol/codex-acp` 1.0
  and later (which replaced the deprecated `@zed-industries/codex-acp`;
  2.1.1 verified), starts Codex as `codex app-server`, the binary named by
  `CODEX_PATH`, and passes none of its own arguments to it. It reads Codex
  configuration from its `CODEX_CONFIG` environment variable, a JSON
  object, and sends that object as the `config` of every thread it starts;
  Codex applies a thread's `config` in the session-flags layer, the one a
  `-c` override writes to (`codex-rs/app-server/src/config_manager.rs`,
  `load_with_cli_overrides`).

  _Resolved (Q127, 2026-11-25):_ the bridged Codex carries the user's hook
  trust the way Q101 carries it, in `CODEX_CONFIG`. The trust is read and
  re-keyed exactly as for native Codex (the same origins, hashes unchanged)
  onto the `CODEX_HOME` the bridged Codex runs with: `held-login-<id>/` on a
  held login, set by the relay's environment, and the session home's
  `.codex` for a local isolated-home launch, set by the ACP adapter. The
  entries go into `hooks.state` of the `CODEX_CONFIG` object the launch
  would otherwise pass: one the operator exported, or the ACP adapter's
  own, is kept with every key it has, and an entry it already holds wins.
  A value that is not a JSON object, whose `hooks` or `hooks.state` is not
  an object, or that names a dotted `hooks.…` key (which Codex applies as an
  override of its own, in no fixed order with the table) is left as it is
  and nothing is carried. The client starts the bridge with that
  environment, the bridge sends it with each thread, and nothing is written;
  a new or changed hook, a hook never trusted and a repository's hooks still
  need review. No flag, subcommand or environment variable of Agent
  Harbor's is added. The deprecated `@zed-industries/codex-acp` is not
  covered: 0.13.0 checks no hook trust at all, and 0.14 to 0.16 take Codex
  configuration only from `-c` arguments on their own command line, which is
  the client's. Rejected:
  - appending the carried `-c hooks={…}` to the bridged command when it
    names `codex-acp`: it rewrites the command line Q96 leaves to the
    client, and the current bridge ignores `-c` anyway;
  - a session-owned copy of `config.toml` in `held-login-<id>/` with the
    trust written in: it breaks the directory's "link every entry" layout,
    so Codex's own edits (a trusted project, a saved model) would no longer
    reach the user's file, which the held-login decision and Q109 rely on;
  - writing the trust into the `config.toml` an isolated session home
    copies: it is the session's copy of the user's file, and Q101 keeps all
    carried trust out of files, so a later launch never inherits trust it
    did not re-derive from the user's own;
  - a Codex environment variable selecting its hook state or configuration
    file: Codex has none apart from `CODEX_HOME`;
  - `bypass_hook_trust` (which the bridge would forward as a thread
    `config` key), for the reason Q101 rejected
    `--dangerously-bypass-hook-trust`: it also runs hooks nobody reviewed.
