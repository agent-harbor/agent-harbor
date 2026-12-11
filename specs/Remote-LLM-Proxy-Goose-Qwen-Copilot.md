# Remote LLM Proxy: Goose, Qwen Code, Copilot CLI and the Antigravity GUI

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: how the proxy serves
> Goose, Qwen Code and GitHub Copilot CLI accounts while the device's agent holds only a
> placeholder (Goose's ChatGPT and SuperGrok logins held on the proxy host), and why the
> Antigravity GUI is not routed. Closes gap G9 of
> [Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md#gaps), except for the parts
> listed in [§ Not served](#not-served).

_Implementation status:_ ✓ the registry kinds and `ah credentials add` / `import goose`,
`qwen`, `copilot` (`ah-cli` `credentials::endpoint_accounts`;
`ah_credentials::endpoint_keys`, `ah_credentials::copilot_login`), Goose's ChatGPT and
SuperGrok logins in the Codex and grok families (`ah_credentials::goose_login`,
`ah_credentials::held::serves_held_families`, Goose's session-scoped `GOOSE_PATH_ROOT`), the proxy side
(`llm_api_proxy::remote::injection`: endpoint-bound keys, the Copilot token; the per-host
allowlists of `remote::path_policy`), the device launch (`ah-cli`
`agent::remote_llm_proxy`: the placeholder descriptors `goose-key`, `qwen-key`, `copilot`,
the removed variables, Copilot's placeholder token), the Antigravity GUI refusal; checked
against the real Goose 1.50.1 (keys and a held ChatGPT login), Qwen Code 0.23.4 and Copilot CLI 1.0.40
([§ Verification](#verification)).

## How the agents authenticate

### Goose

Read from the source of `block/goose` at tag `v1.50.1` (paths under `crates/`) and run
against a local fake provider inside a network namespace with only loopback.

- **Provider and model.** `GOOSE_PROVIDER` and `GOOSE_MODEL`: an environment variable
  outranks `config.yaml` (`$XDG_CONFIG_HOME/goose`, or `<GOOSE_PATH_ROOT>/config`;
  `goose/src/config/base.rs`, `paths.rs`); `goose run --provider --model` outrank both.
- **Secrets.** Environment first, then Goose's secret store: one JSON object in the OS
  keyring (keyring-rs, service `goose`, user `secrets`), or `secrets.yaml` when
  `GOOSE_DISABLE_KEYRING` is set or no keyring answers (`config/base.rs`).
- **API-key providers** (`goose/src/providers/*_def.rs`, `goose-providers/src/api_client.rs`):

  | Provider     | Key                             | Host variable (default)                                      | Header                                    |
  | ------------ | ------------------------------- | ------------------------------------------------------------ | ----------------------------------------- |
  | `openai`     | `OPENAI_API_KEY`                | `OPENAI_HOST` (`https://api.openai.com`), `OPENAI_BASE_PATH` | `Authorization: Bearer`                   |
  | `anthropic`  | `ANTHROPIC_API_KEY`             | `ANTHROPIC_HOST` (`https://api.anthropic.com`)               | `x-api-key`                               |
  | `google`     | `GOOGLE_API_KEY`                | `GOOGLE_HOST` (`https://generativelanguage.googleapis.com`)  | `x-goog-api-key`                          |
  | `xai`        | `XAI_API_KEY`                   | `XAI_HOST` (`https://api.x.ai/v1`)                           | `Authorization: Bearer`                   |
  | `openrouter` | `OPENROUTER_API_KEY`            | `OPENROUTER_HOST` (`https://openrouter.ai`), `api/v1/...`    | `Authorization: Bearer`                   |
  | `databricks` | `DATABRICKS_TOKEN`              | `DATABRICKS_HOST` (required, the workspace's own host)       | `Authorization: Bearer`, else OAuth       |
  | `gcp_vertex` | Application Default Credentials | `{location}-aiplatform.googleapis.com`                       | a token minted at `oauth2.googleapis.com` |

  The adapter of Agent Harbor also honours `OPENAI_BASE_URL` / `OPENAI_API_BASE`.

- **OAuth providers.** `chatgpt_codex` (the Codex CLI's OAuth client, refresh tokens rotate,
  `~/.config/goose/chatgpt_codex/tokens.json`, requests to
  `chatgpt.com/backend-api/codex/responses`), `xai_oauth` (the grok CLI's client, rotating,
  `xai_oauth/tokens.json`), `gemini_oauth` (a Google login against Cloud Code), and
  `github_copilot` (a GitHub device-flow token, exchanged at
  `api.github.com/copilot_internal/v2/token` for a short-lived Copilot token cached in
  `githubcopilot/info.json`).
- **Transport.** reqwest 0.13 with rustls and `rustls-platform-verifier`: `HTTPS_PROXY` is
  honoured; on Linux the roots are read with `rustls-native-certs`, so `SSL_CERT_FILE`
  replaces them (the launch's augmented bundle carries the public roots too); on macOS the
  platform verifier ignores `SSL_CERT_FILE`, and `GOOSE_CA_CERT_PATH` adds a root to the
  provider client on every platform (`goose/src/config/tls.rs`).
- **Other traffic.** With the provider and key in the environment, `goose run --no-session`
  contacts only the provider's host (observed with a logging proxy): telemetry (PostHog) is
  opt-in, the model registry is built in.

### Qwen Code

Read from the installed Qwen Code 0.23.4 bundle (Node.js 24) and run likewise.

- **Auth types.** `openai`, `openai-responses`, `anthropic`, `gemini`, `vertex-ai` and
  `qwen-oauth`, chosen by `--auth-type`, `security.auth.selectedType` of `settings.json`
  (`$QWEN_HOME`, default `~/.qwen`), then the environment.
- **Qwen OAuth is gone.** Qwen discontinued its free OAuth tier on 2026-04-15; 0.23.4 still
  carries the device flow (`chat.qwen.ai/api/v1/oauth2/*`, `oauth_creds.json`), but
  `validateAuthMethod` refuses `qwen-oauth` before any request ("Qwen OAuth free tier was
  discontinued on 2026-04-15"; confirmed offline).
- **API keys.** In the `openai` auth type the key is `Authorization: Bearer` to the base
  URL: `--openai-base-url` / `OPENAI_BASE_URL` / `security.auth.baseUrl`, else DashScope's
  `https://dashscope.aliyuncs.com/compatible-mode/v1` (not OpenAI's). The other DashScope
  endpoints are the Singapore and US regions (`dashscope-intl`, `dashscope-us`, at
  `/compatible-mode/v1`) and the Qwen Coding Plan (`coding[-intl].dashscope.aliyuncs.com/v1`).
  On DashScope hosts it adds `X-DashScope-*` headers that carry no credential.
- **Transport.** undici's `EnvHttpProxyAgent` for every client (`HTTPS_PROXY`, a settings
  `proxy` outranking it); Node trusts `NODE_EXTRA_CA_CERTS`. Usage statistics go to an
  Alibaba RUM host unless `QWEN_USAGE_STATISTICS_ENABLED=0`; Agent Harbor's
  `settings.json` turns them off.

### GitHub Copilot CLI

Read from the Copilot CLI 1.0.40 bundle (a Node.js 24 single executable whose JavaScript
is a gzipped asset) and run likewise.

- **Token sources,** first that yields: an SDK token variable, HMAC keys, internal API-key
  paths, then `COPILOT_GITHUB_TOKEN`, `GH_TOKEN`, `GITHUB_TOKEN`, `$GITHUB_ASKPASS`, then
  the stored login (the OS keychain, service `copilot-cli`, account `<host>:<login>`, or the
  plaintext `$COPILOT_HOME/config.json`, `copilotTokens` with `lastLoggedInUser`; 1.0.21
  wrote `copilot_tokens` / `last_logged_in_user`), then `gh auth token`.
- **Token types.** `copilot /login` (OAuth device flow, an OAuth App) yields a
  non-expiring `gho_` token; fine-grained `github_pat_` tokens with the Copilot Requests
  permission and GitHub App `ghu_` tokens are accepted after a check at
  `api.github.com/copilot_internal/user`; classic `ghp_` tokens are refused. Copilot never
  refreshes a GitHub token.
- **No token exchange.** The GitHub token is sent as `Authorization: Bearer` to the model
  API (`/models`, `/chat/completions`, `/responses`, `/v1/messages`, `/embeddings`,
  `POST /models/session` for the automatic model), whose host
  `copilot_internal/user` names (`endpoints.api`). The built-in GitHub MCP server
  (`<api>/mcp`) receives the same token.
- **The sandbox placeholder.** A token starting with `openshell:resolve:env:` is accepted
  without the `api.github.com` check: Copilot then uses `https://api.githubcopilot.com`,
  skips its user, policy and telemetry calls, and sends the value as the bearer. The
  remaining `api.github.com` call (the MCP registry lookup) carries only that value.
- **Transport.** Its own undici with `EnvHttpProxyAgent`; at start it adds the PEM files of
  `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE` and `CURL_CA_BUNDLE` to Node's default CAs.
  `--no-auto-update` (or `COPILOT_AUTO_UPDATE=false`) disables the update check.

### The Antigravity GUI

`ah agent start --agent antigravity` drives Antigravity 2 (the desktop application, not
the `agy` CLI): on macOS it starts the application with `open -a` only when none runs,
finds the running application's language server, creates the conversation through
`agy agentapi` and returns a poller of that conversation as the agent process. The
language server (a Go binary started by the application with `--standalone`) holds the
Google login (the same keyring entry and token file as `agy`), makes the model calls, and
is started with the application's environment plus the user's login-shell environment.

## Goose accounts (decision Q53)

A Goose account is **one API key of one of Goose's API-key providers**, stored with that
provider (`ah_credentials::endpoint_keys::GooseKey`):
`{"GOOSE_PROVIDER": "<provider>", "<PROVIDER>_API_KEY": "<key>", "GOOSE_MODEL"?: "<model>"}`
for `openai`, `anthropic`, `google`, `xai` or `openrouter`.

- `ah credentials add goose` reads it from the environment: `GOOSE_PROVIDER` names the
  provider (else exactly one of the five key variables must be set), `GOOSE_MODEL` is
  recorded when set. `ah credentials import goose` reads Goose's configuration as Goose
  does: the provider and model of `config.yaml` (or the environment), the key from the
  environment, `secrets.yaml`, then Goose's keyring entry (read last, and only when Goose
  uses the keyring and Agent Harbor's keyring reads are not disabled). Another provider is
  refused, naming it; the remote proxy's placeholder is never stored.
- The key is static and shareable: it is sealed for sync like any static key, and needs no
  custody.
- **On the proxy** the key is presented on its provider's host only, in that provider's
  header (`Authorization: Bearer`, `x-api-key`, `x-goog-api-key`), never on another host
  Goose uses. Goose's hosts are production hosts: `api.openai.com`, `api.anthropic.com`,
  `generativelanguage.googleapis.com`, `api.x.ai` and `openrouter.ai`. `openrouter.ai` is new
  to the intercepted set: it is session-scoped (only a session on a Goose OpenRouter key
  forwards it) and an optional CA host (a CA from before G9 refuses such a session with
  `remote_proxy_ca_rotation_required` until `serve-remote rotate-ca`). Its allowlist admits
  chat completions and the model list; the key-management API (`/api/v1/keys`) is refused.
- **The device's Goose** runs with the account's provider: the capture session's
  descriptor (`{"shape": "goose-key", "provider": "...", "model"?: "..."}`) sets
  `GOOSE_PROVIDER` and, without `--model`, the account's model (else Agent Harbor's
  default for that provider: the device's own `GOOSE_MODEL` may belong to another
  provider). Every served provider's key variable holds the remote-mode placeholder and
  every provider host variable its default (so neither the device's `config.yaml` nor an
  exported host takes the session around the proxy); `OPENAI_BASE_URL`, `OPENAI_API_BASE`,
  `OPENAI_BASE_PATH` and `GOOSE_PATH_ROOT` are removed; `GOOSE_DISABLE_KEYRING=1` keeps
  Goose off the OS keyring, which holds the device's own keys; `GOOSE_CA_CERT_PATH` is the
  verified proxy CA, so Goose trusts it per process on macOS too.

## Goose's ChatGPT and SuperGrok logins (decision Q57)

Goose's `chatgpt_codex` and `xai_oauth` providers sign in with the Codex CLI's and the grok
CLI's OAuth clients, the logins OpenCode's ChatGPT and SuperGrok logins are, and their refresh
tokens rotate. They are therefore served as **held logins of those families**
([Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions), Q39 as amended): one
held Codex ChatGPT login or grok OIDC login serves `codex` (or `grok`), `opencode` and `goose`
sessions alike (`ah_credentials::held::serves_held_families`), and a Goose account and a held
login of one name are refused, because sessions name their account by name only.

- **Custody.** `ah credentials import goose`, on the proxy's credential store, reads the
  login of the provider Goose is configured for from its `tokens.json` (`access_token`,
  `refresh_token`, `id_token`, `expires_at`, `account_id`), stores it as a Codex `auth.json`
  in ChatGPT mode or a grok OIDC entry (`ah_credentials::goose_login`), takes it into custody
  and retires Goose's `tokens.json` after the per-file confirmation, keeping the original
  under the retired name. Elsewhere it is refused, changing nothing: a second copy beside
  Goose's own would be revoked by the provider's reuse detection. Goose's `tokens.json` is
  among the native copies custody looks for when a Codex or grok login is taken into custody
  by any command.
- **The device's Goose** runs Goose's `chatgpt_codex` (or `xai_oauth`) provider, without a
  `--model` on Agent Harbor's default model for OpenAI (or xAI), with a session-scoped
  `GOOSE_PATH_ROOT`: its `config` directory links the prepared Goose configuration except the
  two providers' logins and holds the placeholder `tokens.json` (JWT-shaped placeholder
  tokens, the placeholder refresh token, `expires_at` a year ahead, the held login's account
  id for ChatGPT); its `data` and `state` link the prepared directories, so Goose's sessions
  and logs stay where they are. Goose refreshes 60 (ChatGPT) or 120 (xAI) seconds before
  `expires_at`, with the form-encoded grant of the Codex or grok client at `auth.openai.com`
  or `auth.x.ai`, which the proxy answers with a placeholder (Q20). Its model requests go to
  `chatgpt.com/backend-api/codex/responses` and `api.x.ai/v1`, where the proxy presents the
  held access token (`chatgpt.com` is among Goose's production hosts since Q57).

## Qwen Code accounts (decision Q54)

A Qwen Code account is **one API key and its endpoint**
(`ah_credentials::endpoint_keys::QwenKey`):
`{"OPENAI_API_KEY": "<key>", "OPENAI_BASE_URL": "<endpoint>", "OPENAI_MODEL"?: "<model>"}`,
where the endpoint is one of `https://dashscope.aliyuncs.com/compatible-mode/v1` (the
default, as Qwen Code's), `https://dashscope-intl.aliyuncs.com/compatible-mode/v1`,
`https://dashscope-us.aliyuncs.com/compatible-mode/v1`,
`https://coding.dashscope.aliyuncs.com/v1`, `https://coding-intl.dashscope.aliyuncs.com/v1`
or `https://api.openai.com/v1`.

- `ah credentials add qwen` reads `OPENAI_API_KEY`, `OPENAI_BASE_URL` and `OPENAI_MODEL`;
  `ah credentials import qwen` reads `security.auth.apiKey` / `.baseUrl` and `model.name`
  of Qwen Code's `settings.json`. Another base URL is refused, naming the served ones.
- **Qwen OAuth is not stored:** the login no longer exists upstream, and Qwen Code refuses
  it itself. `import qwen` of a home holding only `oauth_creds.json` fails, saying so.
- **On the proxy** the key is `Authorization: Bearer` on its endpoint's host only. The
  five DashScope hosts are production hosts of Qwen Code, session-scoped (only a session on
  a key of that endpoint forwards its host) and optional CA hosts. Their allowlists admit
  chat completions, Responses, embeddings and the model list under the endpoint's path
  (`/compatible-mode/v1` or `/v1`); DashScope's native API (`/api/v1/...`) is refused. An
  account of an unserved endpoint is `remote_proxy_unsupported_credential`.
- **The device's Qwen Code** runs in its `openai` auth type against the account's base URL
  (the descriptor `{"shape": "qwen-key", "base_url": "...", "model"?: "..."}`; the adapter
  passes `--auth-type openai --openai-base-url`), with the placeholder key; without
  `--model`, the account's model. `QWEN_OAUTH` and `DASHSCOPE_PROXY_BASE_URL` are removed.

## GitHub Copilot CLI accounts (decision Q55)

A Copilot account is **one GitHub token Copilot uses**:
`{"COPILOT_GITHUB_TOKEN": "<token>", "token_kind": "issued-token"}`, a `gho_` OAuth token or
a fine-grained `github_pat_` token (`ah_credentials::copilot_login`).

- `ah credentials add copilot` reads `COPILOT_GITHUB_TOKEN`, `GH_TOKEN` or `GITHUB_TOKEN`
  (Copilot's order); `ah credentials import copilot` reads the `github.com` login of
  Copilot's plaintext `config.json` (both releases' spellings). A login in the OS keychain
  (Copilot's default) is not read: `add` stores it from the environment. A `ghp_` token is
  refused as Copilot refuses it; a `ghu_` token is refused because it expires and Copilot
  keeps no refresh token for it; a GitHub Enterprise login is not imported (its API host is
  not intercepted). The token is static and shareable, sealed for sync like any static
  token, and needs no custody. Copilot accounts are registry accounts now; the token that
  `ah credentials login copilot` mints is still sealed as a vault object only.
- **On the proxy** the token is `Authorization: Bearer` on `api.githubcopilot.com` only
  (session-scoped, an optional CA host, as for OpenCode's Copilot login), never on
  `api.github.com`. The allowlist admits models, the automatic-model session, chat
  completions, Responses, messages and embeddings; the GitHub MCP server (`/mcp`,
  `/mcp/readonly`, which acts on the account's repositories with its token) and the remote
  agent sessions (`/agents/...`) are refused. A stored token the proxy would not store
  (`ghp_`, `ghu_`, anything else) is `remote_proxy_unsupported_credential`.
- **The device's Copilot** runs with `COPILOT_GITHUB_TOKEN=openshell:resolve:env:AH_PROXY_MANAGED`
  (`copilot_login::PLACEHOLDER_TOKEN`): Copilot accepts it without contacting `api.github.com`,
  sends its model requests to `api.githubcopilot.com`, where the proxy replaces it, and
  disables its telemetry. `GH_TOKEN`, `GITHUB_TOKEN`, the askpass, HMAC and Copilot API
  token variables, the host overrides (`COPILOT_API_URL`, `COPILOT_GH_HOST`, `GH_HOST`,
  `COPILOT_DEBUG_GITHUB_API_URL`, `GITHUB_MCP_URL_OVERRIDE`) and the bring-your-own-key
  provider variables are removed, and `--disable-builtin-mcps` is added. The descriptor
  (`{"shape": "copilot"}`) makes the relay forward `api.githubcopilot.com`. Copilot's MCP
  registry lookup on `api.github.com` goes directly from the device carrying only the
  placeholder.

## The Antigravity GUI (decision Q56)

Remote mode **refuses** an `antigravity` launch, naming why, as it refuses the Cursor GUI
(Q47): the launch attaches to the running Antigravity application, and the process it
would wrap in the relay is a poller, not the language server that makes the model calls,
holds the login and owns the network and trust; a placeholder written for the launch would
not reach it, and the user's login-shell environment is layered over the application's.
`agy` serves the same Google login through the proxy (Q32). `llm-proxy.direct-agents`
launches the GUI directly. _Fix direction (unverified):_ start a separate application per
session with its own `HOME` (so its own profile lock and the agy placeholder home of Q32),
wrapped in the relay for the life of the window, with `antigravity` sessions served by
`agy` accounts; whether a second instance starts under another `HOME`, and whether its
language server sends every call through `HTTPS_PROXY`, is not verified.

## Not served

- **Goose's `gemini_oauth` and `github_copilot` providers** and its other key providers
  (Databricks with its workspace host, `gcp_vertex`, Ollama and other self-hosted
  endpoints). `import goose` refuses them, naming the provider. _Fix direction:_ the Gemini
  login joins Gemini CLI's (Q48); Goose's Copilot provider exchanges its GitHub token at
  `api.github.com/copilot_internal/v2/token` for a Copilot token, which the proxy would have
  to perform on the proxy host (as Cursor's exchange, Q45) with a placeholder `info.json` on
  the device.
- **Qwen OAuth**, discontinued upstream (above).
- **Copilot logins kept in the OS keychain** are stored with `add copilot`, not imported.
- **A repository LLM policy that restricts providers** refuses Goose and Qwen Code
  accounts: their provider is per account (in the payload), and the portable policy reads
  an account's provider from its agent (`routing::provider_for_agent`), which names none
  for them. A policy that restricts accounts only serves them.

## Selection and rollover

Selection, affinity, wait-out and switching (Q33-Q37) apply unchanged: a session of each
agent is served by that agent's accounts, and a Goose session also by the held ChatGPT and
grok logins (`ah_credentials::held::accounts_serving`, Q57), whose load and limits count per
account across every agent they serve. For every account selection also uses
the limits the proxy observes in the provider's answers, as for the other agents; a Copilot
account's limits are also read by the account-limits dashboard's Copilot collector.

**An alternate fits the running agent.** Goose's provider and Qwen Code's endpoint are fixed
in the agent's process at launch, from the descriptor of the account the session was first
bound to, and a replay changes only account-bound headers. So every move of a Goose or Qwen
Code session to another account (a runtime switch, a `401` detour, an operator-initiated
switch, a move off a removed account) considers only accounts the running agent can use
unchanged: for Goose, accounts of the session's provider (`GOOSE_PROVIDER`); for Qwen Code,
accounts of the session's base URL. An account that does not fit is not a permitted
alternate, so a session with none waits out its limit as a session with no permitted
alternate does (Q37). Serving a session from an account of another provider or endpoint
takes a new launch.

## Verification

- `crates/llm-api-proxy/tests/remote_goose_qwen_copilot.rs` (the real `serve-remote`, a
  recording provider for every host; test clients as devices):
  `goose_keys_are_presented_on_their_providers_host_only` (each of the five providers'
  keys replaces the placeholder in its own header on its own host; never on another host;
  OpenRouter's key API refused; no key in the log),
  `qwen_keys_are_presented_on_their_endpoint_only` (two endpoints; never another region or
  OpenAI; DashScope's native API refused; an unserved endpoint's account refused),
  `copilot_tokens_replace_the_placeholder_on_copilots_api_only` (the `openshell:` placeholder
  replaced on chat completions, the model session and Responses; `/mcp`, `/mcp/readonly`,
  `/agents/sessions` refused; never on another host; a `ghp_` token not served),
  `unnamed_goose_sessions_are_given_goose_accounts`,
  `held_chatgpt_and_grok_logins_serve_goose_sessions` (a held ChatGPT and a held grok login
  serve Goose sessions with the held access token; Goose's form-encoded placeholder refreshes
  at both token hosts are answered and never reach the provider).
- `crates/ah-cli/tests/held_login_custody_e2e.rs`
  `import_goose_takes_custody_of_its_chatgpt_login_and_retires_tokens_json` (refused on a
  device; on the proxy store a held Codex login, Goose's `tokens.json` retired after the
  confirmation; a Goose key of the held login's name refused).
- Unit tests: `ah_credentials::endpoint_keys`, `ah_credentials::copilot_login`,
  `endpoint_key_descriptors_name_their_host_and_are_checked`, `ah-cli`
  `credentials::endpoint_accounts` (add and import of each agent),
  `goose_logins_are_imported_as_held_logins_on_the_proxy_store_only`,
  `held_codex_and_grok_logins_serve_goose_sessions`,
  `goose_placeholder_tokens_name_the_provider_and_carry_no_secret`,
  `goose_placeholder_root_holds_the_placeholder_and_never_the_own_logins`,
  `goose_token_files_are_copies_of_held_logins`,
  `g9_environment_overrides_point_each_agent_at_the_proxy`,
  `endpoint_key_descriptors_configure_the_adapter`,
  `remote_mode_follows_q5_and_refuses_unsupported_agents` (the Antigravity GUI), the path
  allowlist tests.
- `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`
  `e2e_real_goose_runs_on_a_proxy_openai_key_account`,
  `e2e_real_goose_runs_on_a_proxy_anthropic_key_account`,
  `e2e_real_qwen_code_runs_on_a_proxy_dashscope_key_account`,
  `e2e_real_copilot_cli_runs_on_a_proxy_github_token_account`,
  `e2e_real_goose_runs_on_a_held_chatgpt_login_and_its_refresh_never_reaches_the_provider`
  run the real agent
  (`AH_GOOSE_BINARY`, `AH_QWEN_BINARY`, `AH_COPILOT_BINARY`, else `PATH`;
  `AH_TEST_REQUIRE_REAL_AGENTS=1` turns a missing binary into a failure) through
  `ah agent start` in remote mode against a simulated provider, with the relay's test seam
  refusing every host the proxy does not intercept.

  Observed on 2026-10-25 on Linux, inside a network namespace with only loopback, with
  Goose 1.50.1, Qwen Code 0.23.4 and Copilot CLI 1.0.40 (all four pass): each turn completed
  with the simulated answer printed. Goose on the OpenAI key sent `GET /v1/models` and two
  `POST /v1/chat/completions` to `api.openai.com` with the model the account records; on the
  Anthropic key two `POST /v1/messages` to `api.anthropic.com` with `x-api-key`. Qwen Code
  sent two `POST /compatible-mode/v1/chat/completions` to `dashscope.aliyuncs.com`. Copilot
  sent `GET /models` and `POST /chat/completions` to `api.githubcopilot.com`; its three
  `api.github.com` connections were refused by the test seam without effect on the turn.
  Every request that reached the provider carried the proxy host's key or token, none the
  placeholder; no request carrying the account was tunnelled around the proxy; the key or
  token was nowhere on the device.
  On the held ChatGPT login, with a placeholder expiring at once, Goose ran its
  `chatgpt_codex` provider, refreshed the placeholder twice through the proxy (each answered
  there, no grant at the simulated token endpoint carried the placeholder) and sent two
  `POST /backend-api/codex/responses` to `chatgpt.com`, both with the current held access
  token and the held login's account id; its placeholder `tokens.json` was in the session's
  `GOOSE_PATH_ROOT`, and no token the provider issued was on the device.

**Not verified / remaining.** macOS (Goose's `GOOSE_CA_CERT_PATH`, Node's
`NODE_EXTRA_CA_CERTS`; untested there). Real providers' answers are simulated. Copilot's
`api.github.com` MCP registry call in production gets GitHub's answer to the placeholder
(not observed). A Qwen Code `settings.json` `proxy` outranks the relay's `HTTPS_PROXY`;
such a session reaches its endpoint around the proxy with the placeholder key only and fails
closed. The Antigravity GUI fix direction is unverified.

## Decisions

Resolved open questions of this part. The index of every decision is in
[Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

- **Goose through the proxy.** Goose talks to several providers with one key each, chosen
  by `GOOSE_PROVIDER`; it had no registry kind, and the proxy could not tell which host a
  stored key belongs to.

  _Resolved (Q53, 2026-10-25):_ a Goose account is one key of one of the API-key providers
  `openai`, `anthropic`, `google`, `xai`, `openrouter`, stored with its provider; the proxy
  presents it on that provider's default host only, in that provider's header; the device's
  Goose runs that provider (and the account's model) with the placeholder key, every host
  variable at its default and the keyring off. `openrouter.ai` joins the intercepted set,
  session-scoped. Goose's OAuth providers and self-hosted endpoints were not served by this decision (Q57 serves its ChatGPT and SuperGrok logins).

- **Qwen Code through the proxy.** Qwen Code's keys are OpenAI-compatible and its default
  endpoint is DashScope's, which the proxy did not intercept; Qwen OAuth rotates.

  _Resolved (Q54, 2026-10-25):_ a Qwen Code account is one key and one of six endpoints
  (three DashScope regions, two Coding Plan hosts, OpenAI); the proxy presents it on that
  endpoint's host only; the DashScope hosts join the intercepted set, session-scoped; the
  device's Qwen Code runs in the `openai` auth type against the endpoint. Qwen OAuth is not
  stored: Qwen discontinued it and Qwen Code refuses it.

- **Copilot CLI through the proxy.** Copilot sends its GitHub token to the model API and
  to `api.github.com`; a device given a GitHub-token placeholder would be checked by
  GitHub before any request reaches the proxy.

  _Resolved (Q55, 2026-10-25):_ a Copilot account is a `gho_` or `github_pat_` token; the
  device's Copilot runs with the `openshell:resolve:env:` placeholder, which Copilot sends
  to `api.githubcopilot.com` without checking it at GitHub; the proxy replaces it there
  and nowhere else, refuses the GitHub MCP server and the remote agent sessions, and the
  launch disables Copilot's built-in MCP servers.

- **The Antigravity GUI.** An `antigravity` launch found no account, and serving it would
  route only a poller of the running application.

  _Resolved (Q56, 2026-10-25):_ remote mode refuses the Antigravity GUI, naming `agy` and
  `llm-proxy.direct-agents`, as it refuses the Cursor GUI (Q47); a per-session application
  is the fix direction, unverified.

- **Goose's rotating logins.** Goose's `chatgpt_codex` and `xai_oauth` logins rotate and use
  the Codex and grok CLIs' OAuth clients.

  _Resolved (Q57, 2026-10-25):_ they join the Codex and grok login families (Q39): a held
  login of either serves Goose sessions too, `import goose` on the proxy's store takes Goose's
  login into custody and retires its `tokens.json`, and the device's Goose runs on a
  placeholder `tokens.json` in a session-scoped `GOOSE_PATH_ROOT`, refreshing it through the
  proxy.
