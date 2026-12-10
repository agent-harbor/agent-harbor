<!-- cspell:words keybinds -->

# OpenCode — Integration Notes

> Usually this information can be obtained by checking out command-line help screens or man pages for the agent software.

## Overview

OpenCode is an open-source AI coding assistant CLI tool with TUI and headless server capabilities, supporting multiple AI providers and custom agents.

- **Website**: <https://opencode.ai/>
- **Documentation**: <https://opencode.ai/docs>
- **GitHub**: <https://github.com/anomalyco/opencode> (formerly `sst/opencode`; the archived Go project `opencode-ai/opencode` became Crush)
- **Version**: 0.6.3 when this page was first written; the [§ Credentials](#credentials) research is against 1.19.0

### Task start-up command

OpenCode can be started with a specific task prompt in several ways:

1. **Interactive TUI with prompt**:

   ```bash
   opencode --prompt "Implement a user authentication system"
   ```

2. **Run command with message**:

   ```bash
   opencode run "Generate unit tests for this function"
   ```

3. **Continue last session**:

   ```bash
   opencode --continue
   ```

4. **Continue specific session**:

   ```bash
   opencode --session <session-id>
   ```

5. **With specific model**:

   ```bash
   opencode --model openai/gpt-4 "Refactor this legacy code"
   ```

6. **With custom agent**:
   ```bash
   opencode --agent my-custom-agent "Implement feature X"
   ```

### Checkpointing (point-in-time restore of chat + filesystem)

No official checkpointing mechanism is documented for OpenCode that restores both chat and filesystem state to a specific moment in time.

- Scope: No file‑system snapshotting documented.
- Restore: N/A. Use external VCS or custom workflows if rollback is required.

### Session continuation (conversation resume)

OpenCode materials reference sessions and exports, which concern conversation state rather than workspace snapshots.

- **Session continuation**: `--continue` resumes the last session
- **Session ID resumption**: `--session <id>` resumes a specific session by ID
- **Session export**: `opencode export [sessionID]` exports session data as JSON
- **Session sharing**: `--share` for sharing sessions
- **Automatic session tracking**: Sessions are automatically saved with unique IDs

### Where are chat sessions stored?

- Export format: JSON via `opencode export`
- Persistence: Sessions persist across restarts; storage directory is platform‑specific under the app’s config data directory

### What is the format of the persistent chat sessions?

- Exported JSON structure; trimming to a specific point is not documented. Prefer built‑in export and resume semantics.

### How is the use of MCP servers configured?

OpenCode configures MCP servers in its config file. Source: the documentation
sources at
<https://github.com/anomalyco/opencode/tree/dev/services/site/src/docs/content>
(`config.mdx`, `migrate-v1.mdx`; published at <https://opencode.ai/docs/config/>),
checked 2026-12-04.

- **OpenCode 2:** `mcp.servers.<name>` with `type: "local" | "remote"`;
  a local server takes `command` as an argv array (`command[]`), a remote one
  takes `url`.
- **OpenCode 1 (the local install, 1.19.5):** the flat form `mcp.<name>`
  with the same `type` field.
- Agent Harbor's Extensions translator has no verified OpenCode surface yet:
  its skill and MCP facets are `unverified`, so an Extension's MCP server is
  reported rather than written (the `skills` and `mcp-servers` entries of
  the [configuration facet](../Agent-Capability-Model.md#configuration-facet)).

### Support for custom hooks

OpenCode has no shell-hook configuration. Lifecycle hooks are **JS/TS
plugins**: the `plugins` config key, `.opencode/plugins/` in the project and
`~/.config/opencode/plugins/` for the user. A plugin subscribes to plugin
events (tool before/after, session events); OpenCode 2 changed the plugin
API. Source: `plugins.mdx` at
<https://github.com/anomalyco/opencode/tree/dev/services/site/src/docs/content>,
checked 2026-12-04 (the exact event names were not confirmed).

Agent Harbor's Time Travel integration does not install an OpenCode plugin;
custom agents (`opencode agent create`, `--agent`) and server mode
(`opencode serve`) remain the other extension points.

### Configuration schema: OpenCode 2

OpenCode 2 has shipped and renamed most top-level keys; OpenCode 1 still
reads its own names (the local install is 1.19.5). Source: `config.mdx`,
`commands.mdx`, `agents.mdx`, `permissions.mdx`, `skills.mdx`,
`migrate-v1.mdx` at
<https://github.com/anomalyco/opencode/tree/dev/services/site/src/docs/content>,
checked 2026-12-04.

| OpenCode 1                                       | OpenCode 2                                                                                |
| ------------------------------------------------ | ----------------------------------------------------------------------------------------- |
| `permission: {bash:{pattern:effect}, edit:…}`    | `permissions: [{action, resource, effect: allow\|ask\|deny}]`, ordered, last match wins   |
| `bash`, `task`, `write`/`patch` permission names | `shell`, `subagent`, `edit`                                                               |
| `agent`, `mode`                                  | `agents.<id>` (`mode`: primary/subagent/all; `system`, `permissions[]`, `steps`, `model`) |
| `command`                                        | `commands.<name>`                                                                         |
| `provider`                                       | `providers.<id>`                                                                          |
| `small_model`                                    | `agents.title.model`                                                                      |
| `enabled_providers` / `disabled_providers`       | managed `policies[]` (`provider.use`, `tool.use`)                                         |
| `tui.json` (theme, keybinds)                     | one global `~/.config/opencode/cli.json`                                                  |
| `snapshot`                                       | `snapshots`                                                                               |
| `lsp` runs language servers                      | `lsp` is accepted but **not run**                                                         |

Other concepts, both versions:

- **Commands:** `.opencode/commands/**/*.md`, `~/.config/opencode/commands/`;
  frontmatter `description`, `agent`, `model` (`provider/model#variant`),
  `subagent` (V1 `subtask`); `$ARGUMENTS`, `$1..$n`; `` !`cmd` `` inserts
  shell output.
- **Instructions:** `AGENTS.md` from the working directory up to the project
  root or home (a directory without one uses its `CLAUDE.md`),
  `~/.config/opencode/AGENTS.md`, and the `instructions` key (paths, globs,
  URLs).
- **Skills:** `.opencode/skills/`, `~/.config/opencode/skills`, and for
  compatibility `.claude/skills`, `.agents/skills`, `~/.claude/skills`,
  `~/.agents/skills`.
- **Precedence:** system dir (`/etc/opencode`, `/Library/Application
Support/opencode`) and the MDM plist are highest; then
  `~/.config/opencode/opencode.json(c)`, `opencode.json(c)` from the root to
  the cwd, then `.opencode/opencode.json(c)`.

### Credentials

> **Researched 2026-10-23** against OpenCode **1.19.0** (the `opencode` binary in the
> Nix store, and the source at tag `v1.19.0` of
> [anomalyco/opencode](https://github.com/anomalyco/opencode), formerly `sst/opencode`).
> This replaces an earlier, unverified summary (it claimed keyring storage, which OpenCode does
> not use). The archived Go project `opencode-ai/opencode` is a different agent ([Crush.md](Crush.md)). Paths below are
> relative to `packages/opencode/src/` unless stated. Every claim was checked in the source
> and, where marked, in the binary; no real login was performed.

**Commands.** `opencode auth login [url]` (`auth` is an alias of `providers`; `cli/cmd/providers.ts`) picks a provider
and one of its auth methods; `opencode auth list` prints the store path
(`~/.local/share/opencode/auth.json`) and its entries; `opencode auth logout`. The hidden
`opencode console login|logout|switch|orgs|open` manages the OpenCode Console account
(`cli/cmd/account.ts`). Inside the TUI, `/connect` runs the same methods.

**Store.** Every provider login lives in one JSON file, `$XDG_DATA_HOME/opencode/auth.json`
(default `~/.local/share/opencode/auth.json`, written mode `0600`), keyed by provider id
(`auth/index.ts`, `Auth.set`). There is no keyring. Each entry has one of three shapes:

```json
{
  "openai": {
    "type": "oauth",
    "refresh": "…",
    "access": "…",
    "expires": 1790000000000,
    "accountId": "…"
  },
  "opencode": { "type": "api", "key": "…" },
  "github-copilot": {
    "type": "oauth",
    "refresh": "gho_…",
    "access": "gho_…",
    "expires": 0
  },
  "example.com": { "type": "wellknown", "key": "…", "token": "…" }
}
```

`expires` is milliseconds since the epoch. `OPENCODE_AUTH_CONTENT`, when set to JSON, **replaces
the file as the read source** (`Auth.all`); a refresh still writes the file. Provider API keys are
also read from each provider's environment variables (`OPENCODE_API_KEY`, `OPENAI_API_KEY`,
`ANTHROPIC_API_KEY`, …) and from `provider.<id>.options.apiKey` in `opencode.json`.

The OpenCode Console account is **not** in `auth.json`: it is a row of the `account` table in
the SQLite database `$XDG_DATA_HOME/opencode/opencode.db` (`opencode-<channel>.db` on non-release
channels; `OPENCODE_DB` overrides; `packages/core/src/database/database.ts`, `account/repo.ts`).

**Logins OpenCode 1.19.0 supports**

| Login (auth method label)                                    | Grant and client                                                                                                                                                                                                                                     | Stored as                                                                                                             | Refresh token rotates?                                                                                                                                                                | Hosts                                                                                                                                                                                                                                                                                          |
| ------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| OpenCode Zen (pay-as-you-go) and OpenCode Go (subscription)  | API key created at `https://opencode.ai/auth`, pasted into `/connect`                                                                                                                                                                                | `auth.json` `opencode` / `opencode-go`: `{type:"api",key}`; or `OPENCODE_API_KEY`                                     | No refresh token: a static key                                                                                                                                                        | Inference, 1.19.4: `opencode.ai/inference/{openai/v1,anthropic/v1,google/v1beta}/…` (Zen) and `opencode.ai/inference/go/…` (Go), one base per protocol (`responses`, `chat/completions`, `messages`, `models/…:generateContent`); 1.19.0: `opencode.ai/zen/v1/…` and `opencode.ai/zen/go/v1/…` |
| OpenCode Console account (`opencode console login`)          | RFC 8628 device grant, client id `opencode-cli`: `POST {server}/auth/device/code`, poll `POST {server}/auth/device/token`; `server` defaults to `https://opencode.ai/console` (`account/account.ts`)                                                 | `opencode.db` table `account` (`access_token`, `refresh_token`, `token_expiry`)                                       | **Yes, client side**: the refresh answer's `refresh_token` replaces the stored one (`refreshToken` → `repo.persistToken`). The Console server is closed source; treat it as rotating. | `opencode.ai/console` (`/auth/device/*`, `/api/user`, `/api/orgs`, `/api/config`); the token is exported to the org's config as `OPENCODE_CONSOLE_TOKEN`                                                                                                                                       |
| ChatGPT Pro/Plus (browser) and ChatGPT Pro/Plus (headless)   | Codex's own OAuth client (see [§ ChatGPT sign-in](#chatgpt-sign-in-codex-client)); `plugin/openai/codex.ts`                                                                                                                                          | `auth.json` `openai`: `{type:"oauth",refresh,access,expires,accountId}`                                               | **Yes**: same token endpoint and client as Codex, whose refresh tokens rotate with reuse detection (`refresh_token_reused`, `codex-rs/login/src/auth/util.rs`)                        | `auth.openai.com`; inference `chatgpt.com/backend-api/codex/responses`                                                                                                                                                                                                                         |
| GitHub Copilot (`Login with GitHub Copilot`)                 | GitHub OAuth device flow with OpenCode's own GitHub OAuth app, client id `Ov23li8tweQw6odWQebz` (`plugin/github-copilot/copilot.ts`); GitHub.com or a GitHub Enterprise domain                                                                       | `auth.json` `github-copilot`: the `gho_` token as both `refresh` and `access`, `expires: 0`, optional `enterpriseUrl` | No: a non-expiring GitHub OAuth token, never refreshed                                                                                                                                | `github.com/login/device/code`, `github.com/login/oauth/access_token`; inference `api.githubcopilot.com` (or `copilot-api.<enterprise>`) with the `gho_` token as Bearer (no `copilot_internal` exchange)                                                                                      |
| SuperGrok Subscription (`plugin/xai.ts`)                     | RFC 8628 device grant at `https://auth.x.ai/oauth2/device/code`, token `https://auth.x.ai/oauth2/token`, **the grok CLI's client id** `b1a00492-073a-47ea-816f-4c329264a828`, scope `openid profile email offline_access grok-cli:access api:access` | `auth.json` `xai`: `{type:"oauth",refresh,access,expires}`                                                            | **Yes**: the plugin keeps the answer's `refresh_token` and says xAI consumes the old one ("a rotating refresh_token", single-flight refresh)                                          | `auth.x.ai`; inference `api.x.ai/v1` (not grok CLI's `cli-chat-proxy.grok.com`)                                                                                                                                                                                                                |
| Provider API keys (OpenAI, Anthropic, Google, OpenRouter, …) | `Manually enter API Key`, or the provider's environment variable                                                                                                                                                                                     | `auth.json` `<provider>`: `{type:"api",key}`                                                                          | No                                                                                                                                                                                    | The provider's own API host                                                                                                                                                                                                                                                                    |
| Other built-in auth plugins                                  | GitLab Duo (`opencode-gitlab-auth`), Poe (`opencode-poe-auth`), Cloudflare Workers AI / AI Gateway, Azure, DigitalOcean, Snowflake Cortex, Modal, Cerebras (`plugin/index.ts`, `internalPlugins`)                                                    | `auth.json`                                                                                                           | Not researched                                                                                                                                                                        | Per provider                                                                                                                                                                                                                                                                                   |
| Well-known enterprise auth (`opencode auth login <url>`)     | Reads `<url>/.well-known/opencode` and runs its `auth.command` for a token (`cli/cmd/providers.ts`)                                                                                                                                                  | `auth.json` `<url>`: `{type:"wellknown",key,token}`                                                                   | Not applicable                                                                                                                                                                        | The organisation's own server                                                                                                                                                                                                                                                                  |

**No Claude subscription login.** OpenCode no longer ships a Claude Pro/Max login: the docs state
the bundled plugins were removed "as of 1.3.0" because Anthropic prohibits that use
(`packages/web/src/content/docs/providers.mdx`). Confirmed in the binaries: 1.2.27 carries the
`opencode-anthropic-auth` plugin, 1.19.0 carries neither it nor Claude Code's OAuth client id
(`9d1c250a-…`). The `Claude Pro/Max` strings left in 1.19.0 are untranslated UI labels. An
Anthropic **API key** still works.

<a id="chatgpt-sign-in-codex-client"></a>

**ChatGPT sign-in (`plugin/openai/codex.ts`, `CodexAuthPlugin`).** Both methods are verified in
the 1.19.0 binary (the client id and `deviceauth/usercode` are present):

- **Client id** `app_EMoamEEZ73f0CkXaXp7hrann` — **the Codex CLI's** (`codex-rs/login`
  `CLIENT_ID`, and AH's `ah_credentials::held::CODEX_CLIENT_ID`). Issuer `https://auth.openai.com`.
- **Browser method** (`ChatGPT Pro/Plus (browser)`): authorization code with PKCE (S256) and a
  loopback redirect `http://localhost:1455/auth/callback` (Codex's port).
  `GET https://auth.openai.com/oauth/authorize` with `response_type=code`, `scope=openid profile
email offline_access`, `id_token_add_organizations=true`, `codex_cli_simplified_flow=true`,
  `originator=opencode`, `state`; token `POST https://auth.openai.com/oauth/token`
  (`grant_type=authorization_code`, form-encoded). Codex asks the same, plus the scopes
  `api.connectors.read api.connectors.invoke`, with `originator=codex_cli_rs`
  (`codex-rs/login/src/server.rs`, `build_authorize_url`).
- **Headless method** (`ChatGPT Pro/Plus (headless)`): Codex's device-code variant, not RFC 8628.
  `POST https://auth.openai.com/api/accounts/deviceauth/usercode` `{client_id}` →
  `{device_auth_id, user_code, interval}`; the user opens `https://auth.openai.com/codex/device`
  and enters the code; `POST …/api/accounts/deviceauth/token` `{device_auth_id, user_code}` is
  polled (403/404 = pending) until it answers `{authorization_code, code_verifier}`, which is
  exchanged at `/oauth/token` with `redirect_uri=https://auth.openai.com/deviceauth/callback`.
  This is exactly `codex login --device-auth` (`codex-rs/login/src/device_code_auth.rs`).
- **Account id**: the `chatgpt_account_id` claim (top level, else under
  `https://api.openai.com/auth`), else `organizations[0].id`, read from the `id_token`, else from
  the access token (`extractAccountId`). The `id_token` itself is **not stored**.
- **Refresh**: when `expires` (the stored field, not the JWT `exp`) has passed,
  `POST /oauth/token` `grant_type=refresh_token&client_id=…` (form-encoded); the answer's
  `refresh_token` **replaces** the stored one and `expires = now + expires_in` (default 3600 s).
  Single-flight per process only; two processes sharing one `auth.json` can race, and a reused
  refresh token revokes the family.
- **Model calls**: the AI SDK targets `api.openai.com/v1/responses`; the plugin's `fetch` rewrites
  every `/v1/responses` and `/chat/completions` request to
  `https://chatgpt.com/backend-api/codex/responses`, replaces `Authorization` with
  `Bearer <access>`, adds `ChatGPT-Account-Id`, `originator: opencode`, `session-id`, and
  `x-openai-internal-codex-residency` when the token carries a residency. With an OAuth login the
  model list is cut to the ChatGPT-plan models. `OPENCODE_EXPERIMENTAL_WEBSOCKETS` (pre-release
  default) uses a WebSocket to the same endpoint.

**Interchangeability with Codex.** The tokens are issued to the same client, so an OpenCode
ChatGPT login and a Codex ChatGPT login are the same kind of credential; each login is its own
rotation family. A Codex `auth.json` converts to an OpenCode entry without a network call
(`refresh`, `access`, `accountId`, `expires` from the access token's `exp`). The reverse needs an
`id_token`, which OpenCode drops; the first refresh answer carries one.

**TLS and proxy.** OpenCode is a Bun single-file executable; Bun honours `HTTPS_PROXY` and
`NODE_EXTRA_CA_CERTS`.

```yaml
# ah:credentials
kind: rotating-oauth # the ChatGPT and SuperGrok logins; Zen/Go and provider keys are static-key
native_paths: ['~/.local/share/opencode/auth.json', '~/.local/share/opencode/opencode.db']
auth_modes: ['api_key', 'oauth_subscription', 'device_code']
rotation: true # ChatGPT (OpenAI), SuperGrok (xAI), Console; not Zen/Go keys or Copilot
reuse_detection: true # OpenAI and xAI revoke the family on reuse
headless_token: OPENCODE_AUTH_CONTENT # replaces auth.json as the read source
token_lifetime: null
subscription_backed: true # ChatGPT, SuperGrok, Copilot, OpenCode Go
multi_executor: per-executor # rotating logins; Zen/Go keys are shareable
```

### Agent Harbor: stored accounts and the remote LLM proxy

Implemented for gap G5 of [Remote-LLM-Proxy-Coverage.md](../Remote-LLM-Proxy-Coverage.md)
(decision Q39 of [Remote-LLM-Proxy-Held-Logins.md](../Remote-LLM-Proxy-Held-Logins.md)):

- `ah credentials import opencode [NAME]` reads `OPENCODE_AUTH_CONTENT` (when it holds JSON) or
  `auth.json` and stores one account per servable login: Zen, Go and Copilot logins and
  OpenAI/Anthropic/Google keys as `opencode` accounts (OpenCode's own entry); the ChatGPT login as
  a held `codex` login and the SuperGrok login as a held `grok` login, on the remote LLM proxy host
  only, where custody retires the `openai` and `xai` entries of OpenCode's `auth.json` after a
  per-file confirmation (the original kept as `auth.json.retired-by-agent-harbor-<timestamp>`,
  the file rewritten atomically with OpenCode's other logins)
  ([CLI/credentials.md § add / import](../CLI/credentials.md#ah-credentials-add--import)).
  `ah credentials add opencode` is refused.
- In remote mode the proxy selects an OpenCode session's account among its `opencode` accounts and
  the held Codex and grok logins. The device's OpenCode receives a placeholder in its own
  `auth.json` layout in `OPENCODE_AUTH_CONTENT` (refresh token and key `ah-proxy-managed`,
  `expires` a year ahead in milliseconds, the held login's `accountId`), so nothing is read from
  or written to its `auth.json` at launch. The proxy presents the Zen or Go key on `opencode.ai`
  in whichever of `Authorization: Bearer`, `x-api-key` and `x-goog-api-key` the request carries,
  the Copilot token on `api.githubcopilot.com` (routed for such a session only), and the held
  ChatGPT and SuperGrok tokens on `chatgpt.com` and `api.x.ai`. OpenCode's own refresh of a
  placeholder (`POST auth.openai.com/oauth/token` or `auth.x.ai/oauth2/token`, form-encoded) is
  answered by the proxy and never reaches the provider.
- The device's OpenCode runs a model of the placeholder login's provider
  (decision Q106 of [Remote-LLM-Proxy-Held-Logins.md](../Remote-LLM-Proxy-Held-Logins.md#decisions)):
  an explicit `--model` (Agent Harbor's, or after `--`) stands, and so does a
  configured or recent model already on that provider; otherwise the launch
  passes `--model openai/<built-in model>` for a held ChatGPT login (`xai/…` for
  SuperGrok, and `openai/…`, `anthropic/…` or `google/…` for an `opencode`
  account that is that provider's API key, whose placeholder is filed under
  the provider's id), the one exception to
  [Model-Selection.md](../Model-Selection.md). Without it a fresh OpenCode configuration picks an OpenCode Zen
  model, which the proxy does not present the account on.
- Verified with the real OpenCode 1.19.4 on Linux (`held_login_remote_launch_e2e.rs`): a turn on a
  held ChatGPT login with a forced placeholder refresh, a turn on a Zen key (reaching
  `opencode.ai/inference/openai/v1/responses`, the Zen path since 1.19.4; 1.19.0 used
  `/zen/v1/responses`, which the proxy still passes), and a turn on an OpenCode account that is an
  OpenAI API key (presented on `api.openai.com`). Hermetic runs set
  `OPENCODE_DISABLE_MODELS_FETCH`, `OPENCODE_DISABLE_AUTOUPDATE`, `OPENCODE_DISABLE_LSP_DOWNLOAD`
  and `OPENCODE_DISABLE_SHARE`; `OPENCODE_DISABLE_DEFAULT_PLUGINS` must not be set, because it also
  disables the ChatGPT (`CodexAuthPlugin`) and SuperGrok plugins.

### Credential switching

Cross-agent design, methods M1-M6 and the decision rules: [Credential-Switching.md](Credential-Switching.md) (ACS-AREQ1); protocol and record format: [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md).

**Native login rewritten:** `~/.local/share/opencode/auth.json` (`openai`, `type: oauth`, the ChatGPT login). **Routing:** `HTTPS_PROXY` + `NODE_EXTRA_CA_CERTS`. **Sessions:** `opencode run` and the TUI. OpenCode sends a title request beside the turn; the probe answers it and holds the turn's own request.

Measured with `just probe-agent-credential-switch-versions` (every pinned version) and `just probe-agent-credential-switch-methods` (the default version and the versions installed on the measuring host); records in `agent-credential-switching/opencode.jsonl`. Cells: the account the retries carried (`B` = the new login; "kept A (n retries)" = every retry carried the old one), or for _next turn_ the account of the session's next turn after the switch; "turn failed" when the agent gave up the turn; in parentheses what else the run showed (a refresh grant, a revocation). Faults are the agent's retryable status, `401`, and none (next turn).

| Versions         | native-file, 503   | native-file, 401       | native-file, next turn |
| ---------------- | ------------------ | ---------------------- | ---------------------- |
| 1.14.31 – 1.19.0 | B on the 1st retry | no retry (turn failed) | B                      |

| Versions | second-session-login, 503 | second-session-login, 401 | second-session-login, next turn | ui-login, 503          | ui-login, 401          |
| -------- | ------------------------- | ------------------------- | ------------------------------- | ---------------------- | ---------------------- |
| 1.14.31  | B on the 1st retry        | no retry (turn failed)    | B                               | no retry (turn failed) | no retry (turn failed) |
| 1.18.31  | B on the 1st retry        | no retry (turn failed)    | B                               | no retry (turn failed) | no retry (turn failed) |
| 1.19.0   | B on the 1st retry        | no retry (turn failed)    | B                               | no retry (turn failed) | no retry (turn failed) |

Measured 2026-10-26.

**What the runs show:**

- OpenCode reads `auth.json` for every request, so the retry of a `503` already carries the new account, as does the next turn; only the `ChatGPT-Account-Id` header changes with it.
- A `401` is not retried: the turn fails.
- **Second-session login** (`opencode auth login`, OpenAI → "ChatGPT Pro/Plus (headless)", Codex's device-code endpoints): completes and writes `auth.json`; the running session's retry carries the new account.
- **Programmatic:** the server's `PUT /auth/:id` writes the same `auth.json` the native-file switch rewrites.
- **UI login** (`/connect` while the turn is pending): the dialog opens over the pending turn and the headless login completes, but the pending turn is not retried.
- **Login in `OPENCODE_AUTH_CONTENT`** (how a remote-mode Agent Harbor launch hands OpenCode its placeholder, [Remote-LLM-Proxy-Coverage.md](../Remote-LLM-Proxy-Coverage.md) G5): OpenCode 1.19.0 reads it in place of `auth.json` for the whole session, so a rewritten file is not read; every retry kept the old account (2026-10-27, [Credential-Switching-Measurement.md § Login delivered in the environment](Credential-Switching-Measurement.md#login-delivered-in-the-environment)).

**Selected strategy:** Every measured version: **M1** (rewrite the file, answer `503`) where OpenCode reads its login from `auth.json`. A remote-mode launch, which hands the login in `OPENCODE_AUTH_CONTENT`, is substituted (M6) until [Credential-Switching-Shim.md](Credential-Switching-Shim.md) Q4 is decided.

**Needs a real test account:** The ChatGPT device approval of the login methods.

### Agent Harbor Output Options Mapping

OpenCode has partial support for different output modes.

| AH Option                     | Values      | OpenCode Option             | Notes                               |
| ----------------------------- | ----------- | --------------------------- | ----------------------------------- |
| `--output-format=text`        | text        | (default)                   | Full TUI with live updates          |
| `--output-format=basic-text`  | basic-text  | `-q` / `--quiet`            | Disables spinner, quiet mode        |
| `--output-format=json`        | json        | `-f json`                   | JSON output in non-interactive mode |
| `--output-format=stream-json` | stream-json | Not documented              | Feature requested in issues         |
| `--non-interactive`           | -           | (inherent in non-TUI modes) | Non-interactive execution           |

**Supported Combinations:**

| Output Format     | Output Flavor | Non-Interactive | Supported | OpenCode Args    | Fallback |
| ----------------- | ------------- | --------------- | --------- | ---------------- | -------- |
| text              | native        | no              | ✓         | (default)        | -        |
| basic-text        | native        | no              | ✓         | `-q`             | -        |
| json              | native        | yes             | ✓         | `-f json`        | -        |
| basic-text + json | native        | yes             | ✓         | `-q -f json`     | -        |
| stream-json       | native        | yes             | ✗         | -                | json     |
| basic             | stream-json   | native          | ✗         | -                | json     |
| \*                | \*            | ah              | ✓         | Normalized by AH | -        |

Notes:

- OpenCode uses `-f json` for JSON output (not `--output-format`)
- `-q` / `--quiet` disables spinner animation for scripting
- Stream-JSON support has been requested but not yet documented
- JSON Lines parsing available through opencode-mcp integration
- Output flavor `ah` is handled by Agent Harbor's normalization layer
- Use `--strict-output-spec` to fail instead of falling back

### Known Issues

- **Early development**: As a newer tool (v0.6.3), some features may be in active development
- **Provider compatibility**: Feature availability may vary across different AI providers
- **Network dependency**: Requires internet access for AI provider communication
- **TUI limitations**: Terminal user interface may have limitations on some systems
- **Agent customization**: Custom agent creation and management features are still evolving
- **No stream-json**: Streaming JSON output not yet documented

## Findings — Session File Experiments (2025-09-10)

- Tooling: `docs/research/Tools/SessionFileExperiments/opencode.py` runs a minimal interactive session (pexpect‑only).
- Storage (observed): No sessions persisted yet on this machine; `opencode export` reports "No sessions found". Logs present under `~/.local/share/opencode/log/` with per‑run logs like `2025-09-09T233616.log`.
- Export: Use `opencode export [sessionID]` to export session JSON when sessions exist. Back up and trim mid‑array with `trim_json_array_midpoint()` when experimenting.

How to produce session files (recommended procedure):

- Start: `opencode --prompt "Create a file 'experiment.tmp' with one line, then print it."`
- Follow-up: "Append a second line and show the file again."
- After activity, run: `opencode export` (or `opencode export <sessionID>`) to write JSON to stdout; save it to a file.
- Then back up and trim mid‑array using `trim_json_array_midpoint()`.

## ACP Mode for Integration Testing

OpenCode supports the Agent Client Protocol (ACP) for programmatic agent-client communication.
This is the recommended mode for automated integration testing with the LLM API Proxy.

### Launching OpenCode in ACP Mode

```bash
# Basic ACP mode (uses stdin/stdout for JSON-RPC 2.0)
opencode acp

# With specific working directory
opencode acp --cwd /path/to/project

# With network options (for remote connections)
opencode acp --port 8000 --hostname 127.0.0.1
```

**Source Reference**: `vendor/opencode/packages/opencode/src/cli/cmd/acp.ts`

### ACP Protocol Details

OpenCode implements the Agent Client Protocol with JSON-RPC 2.0 over stdin/stdout:

| ACP Method        | Support | Description                                                 |
| ----------------- | ------- | ----------------------------------------------------------- |
| `initialize`      | ✓       | Protocol negotiation with capability exchange               |
| `session/new`     | ✓       | Create new session, returns session_id and available models |
| `session/load`    | ✓       | Load existing session with history replay                   |
| `session/prompt`  | ✓       | Send user message, receive streaming response               |
| `session/cancel`  | ✓       | Abort current operation                                     |
| `setSessionModel` | ✓       | Change model for session                                    |
| `setSessionMode`  | ✓       | Switch operational mode (ask, code, architect)              |

**SessionUpdate Events**: OpenCode streams updates via `sessionUpdate` notifications:

- `agent_message_chunk` - Assistant response text chunks
- `agent_thought_chunk` - Thinking/reasoning blocks
- `tool_call` - Tool invocation with status (Pending → InProgress → Completed/Failed)
- `tool_call_update` - Tool execution progress and results
- `plan` - Todo list / plan entries

**Source Reference**: `vendor/opencode/packages/opencode/src/acp/agent.ts`

### Turn Completion Over ACP

ACP ends a prompt turn with the `session/prompt` response, sent after the
turn's `session/update` notifications
([Prompt Turn](https://agentclientprotocol.com/protocol/prompt-turn)), so a
client reads a reply as the `agent_message_chunk` updates that precede the
response. opencode releases before **1.18.14** break that order, including
1.14.31, the version the Agent Harbor dev shell pins:

- The adapter relays text deltas from a background loop over its own HTTP
  server's event stream, and fetches the whole message over HTTP before
  forwarding each delta. `prompt` answers as soon as its HTTP prompt call
  returns and does not wait for that loop, so the last deltas of a reply can
  reach the client **after** the response (`packages/opencode/src/acp/agent.ts`
  at `v1.14.31`: `runEventSubscription`, the `message.part.delta` case of
  `handleEvent`, and `prompt`; `src/acp/service.ts` and `src/acp/event.ts`
  from the 1.17 line). In a traced run of `e2e_agent_fork_acp_capability_probe`
  the reply `FORK-ANSWER-oc` arrived as `F` and `OR` before the response and
  `K` after it.
- Nothing in those releases marks the end of a reply. The loop forwards only
  model-driven events (text and reasoning deltas, tool parts, permission
  requests); the `usage_update` is sent by `prompt` itself; and the history
  replays of `session/load` and `session/fork` are sent by their request
  handlers. No message, and nothing a client can send, is ordered after the
  last delta.
- 1.18.14 fixed it: `prompt` runs inside `runUntilIdle` (`src/acp/event.ts`)
  and answers only once the same loop has handled the session's
  `session.status` idle event, which is queued after the turn's deltas.

**Agent Harbor's mitigation.** The agent-fork ACP host
(`crates/ah-agents/src/agent_fork/acp_host.rs`) identifies opencode by
`agentInfo.name` `OpenCode` from `initialize`. For a release before 1.18.14,
or a version that is not a plain `MAJOR.MINOR.PATCH` release (a source build
reports `local`), it keeps collecting the session's updates after the
`session/prompt` response until the session has sent nothing for one second,
bounded by the request timeout. opencode 1.18.14 and later, and every other
agent, get the exact ACP rule with no added latency.

**Limit.** The quiet window is a heuristic, not a guarantee. The largest gap
measured between two deltas of one reply across fifteen runs of
`e2e_agent_fork_acp_capability_probe` was 86 ms, so one second leaves an
order of magnitude of headroom. But if the host stalls the adapter's relay for
longer than a second after the response (for example, a heavily overloaded
machine), the reply is cut short, and the late deltas are then read as the
start of the session's next turn, if one follows soon enough. Each opencode
turn also costs one extra second. Neither limit applies from 1.18.14, so
moving the dev-shell pin to 1.18.14 or later removes the mitigation from use
entirely.

Two deterministic workarounds exist for the affected releases, and Agent
Harbor uses neither. Forking the session again after each turn and reading
the fork's history replay would persist an extra opencode session per turn in
the user's session store, which opencode cannot close over ACP. Reading the
reply from opencode's HTTP API (`opencode acp --port`) would couple the
generic ACP host to a second, opencode-specific interface.

### Configuring OpenCode to Use LLM API Proxy

OpenCode's provider system allows pointing to a custom LLM endpoint. Create an `opencode.jsonc`
file in the project directory:

```jsonc
{
  "$schema": "https://opencode.ai/config.json",
  "provider": {
    "test-proxy": {
      "name": "LLM API Proxy",
      "npm": "@ai-sdk/openai-compatible",
      "options": {
        "baseURL": "http://localhost:18081/v1",
        "apiKey": "test-session-key",
      },
      "models": {
        "test-model": {
          "name": "Test Model",
          "id": "gpt-4",
          "tool_call": true,
          "limit": {
            "context": 128000,
            "output": 4096,
          },
        },
      },
    },
  },
  "model": "test-proxy/test-model",
  "disabled_providers": ["anthropic", "openai", "google"],
}
```

**Key Configuration Points**:

1. **baseURL**: Must include `/v1` path (e.g., `http://localhost:18081/v1`)
2. **apiKey**: Used for session isolation in the proxy (can be dummy for testing)
3. **npm**: Use `@ai-sdk/openai-compatible` for OpenAI-style API or `@ai-sdk/anthropic` for Anthropic
4. **disabled_providers**: Prevents OpenCode from using real LLM providers
5. **model**: Format is `{provider-id}/{model-id}` (e.g., `test-proxy/test-model`)

**Source References**:

- Provider configuration: `vendor/opencode/packages/opencode/src/provider/provider.ts`
- Config loading: `vendor/opencode/packages/opencode/src/config/config.ts`

### Configuration Precedence

OpenCode loads configuration in this order (later overrides earlier):

1. Remote well-known configs (lowest priority)
2. Global user config (`~/.config/opencode/opencode.json(c)`; checked 2026-12-04 against `config.mdx`, see [Configuration schema: OpenCode 2](#configuration-schema-opencode-2))
3. Custom config via `--config` flag
4. Project config (`./opencode.jsonc` in working directory)
5. Inline config via `OPENCODE_CONFIG_CONTENT` env var (highest priority)

### Using Anthropic API Style

For testing with Anthropic API format:

```jsonc
{
  "provider": {
    "test-proxy-anthropic": {
      "name": "LLM API Proxy (Anthropic)",
      "npm": "@ai-sdk/anthropic",
      "options": {
        "baseURL": "http://localhost:18081",
        "apiKey": "test-session-key",
      },
      "models": {
        "claude": {
          "id": "claude-3-5-sonnet-20241022",
          "tool_call": true,
          "limit": { "context": 200000, "output": 8192 },
        },
      },
    },
  },
  "model": "test-proxy-anthropic/claude",
}
```

**Note**: Anthropic baseURL does NOT include `/v1` (endpoint is `/v1/messages`).

### Local OpenCode Build

A local build of OpenCode is available in the nix dev shell as `opencode-local`, built from
the git submodule at `vendor/opencode`. This allows:

- Pinning to a specific version for reproducible testing
- Adding debugging hooks or test-specific patches
- Fixing ACP protocol mismatches without waiting for upstream

```bash
# Use local build
opencode-local acp

# Modify source and rebuild
cd vendor/opencode
vim packages/opencode/src/acp/agent.ts
git add -A && git commit --no-gpg-sign -m "fix: ACP compatibility"
cd ../..
nix flake update opencode-local
```

## Live-upgrade declaration

The per-agent part of [Live-Upgrades.md § Session Activity, Checkpoints and Restart Capture](../Live-Upgrades.md#session-activity-checkpoints-and-restart-capture)
(fields defined in its § Per-agent declarations). "Verified" means observed on
real traffic; "assumption" means not yet observed, to be verified by LU-M5
with the version probe and tests that `RecoveryCapability`
([Agent-Session-Supervision.md §6](../Agent-Session-Supervision.md#6-versioned-recovery-capability-contract))
records for each version range.

| Field              | Declaration                                                                                                                                                                    |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `resume`           | `opencode --session <id>`; the id is in `opencode.db` (§ Session continuation). Verified in code (`session_forker.rs`).                                                        |
| `quit`             | assumption: `/exit`.                                                                                                                                                           |
| `idle_prompt`      | assumption.                                                                                                                                                                    |
| `turn_end_report`  | the root `session.status` idle event, read by the AH plugin (in code; not observed in this work).                                                                              |
| `sub_agent_report` | assumption: child sessions in `session.status`.                                                                                                                                |
| `background_store` | assumption: none beyond the process tree.                                                                                                                                      |
| `watcher_classes`  | assumption: as the generic relay rules.                                                                                                                                        |
| `rearm`            | measured on 1.19.4 in the lab: the background tail of a killed turn survived as an orphan and the resumed agent did not re-arm it; the resumed TUI shows the stale tool part.  |
| `resume_behavior`  | measured on 1.19.4 in the lab (mock LLM): after a checkpoint stop and after a mid-turn stop, opencode --session made no request in 40 to 45 s, so it starts no turn by itself. |
| `draft`            | assumption: read from the input box on screen.                                                                                                                                 |
| `quirks`           | no `AH_OPENCODE_BINARY` override, so the pending-upgrade check resolves it from the search path only.                                                                          |
| `tested_versions`  | 1.19.4 (resume_behavior measured in the lab).                                                                                                                                  |

_Amendment (LU-M6 other agents, proposed by the LU-M6 session; awaiting
approval):_ `quit`: `/exit` at the idle prompt, measured on 1.19.4 in the lab
as typed keys (`specs/evidence/live-upgrades-lu-m5/resume-behavior.md`). It
is not declared to the runner yet: whether it works as one write with its
Enter, and which keys empty the input box, are not measured, and the
workspace's `third-party/opencode` clone is the archived Go project of the
same name (`opencode-ai/opencode`, v0.0.55), not the OpenCode this
declaration covers, so neither can be read from source.
