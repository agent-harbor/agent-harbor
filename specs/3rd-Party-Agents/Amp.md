# Amp — Integration Notes

## Overview

Amp is Sourcegraph's autonomous AI coding agent, launched in July 2025 as the official successor to Cody. It provides agentic capabilities for complex coding tasks.

- **Website**:
  - <https://ampcode.com/>
  - <https://sourcegraph.com/amp>
- **Documentation**:
  - <https://ampcode.com/manual>
  - <https://ampcode.com/manual/appendix>
  - <https://ampcode.com/security>
- **GitHub**: (Core CLI source is not publicly available as a clean OSS repo, but several official/community repos exist.)
  - Official examples/guides: <https://github.com/sourcegraph/amp-examples-and-guides>
  - Official contrib tools/commands: <https://github.com/sourcegraph/amp-contrib>
- **Version tested**: 0.0.1792022479-ge66e24 for [§ Credentials](#credentials) (2026-10-23, real binary against a local fake server); other sections were not executed locally.
  Reverse-engineering references (community extraction): Amp CLI v0.0.1770366910-g1852ef (dated 2026-02-06)
- **nix-ai-tools**: Available as `amp` package (version 0.0.1760534862-gbac8c1)
- **Short description**: Autonomous coding agent built for teams with no token constraints, successor to Cody. It runs as a terminal TUI and editor extensions, organises conversations into “threads” (server-stored, shareable) and can use built-in tools, toolboxes, and MCP servers. Amp supports a non-interactive “execute” mode and a streaming JSON interface designed for programmatic integrations.

## Important Context

**Cody Deprecation**: Cody Free, Pro, and Enterprise Starter plans were discontinued on July 23, 2025. Amp is the official successor with enhanced agentic capabilities.

**Design Philosophy**: Unlike traditional code completion tools (e.g., GitHub Copilot), Amp actively collaborates with users through thread-based interactions, confirming, explaining, and revising actions before applying them.

### Task start-up commands

Amp provides multiple access methods:

1. **CLI mode**:

   ```bash
   amp
   ```

2. **VS Code extension**: Available as VS Code extension for GUI-based interaction

3. **Browser-based**: Can run directly in browser

**Direct prompt on the CLI**

- Interactive TUI (no prompt): `amp` starts the interactive terminal UI.
- Execute (single-shot) mode with prompt: `amp -x "…"` (aka `--execute`) sends one message, waits for the agent to end its turn, prints the final message, then exits.
- Piping as the first message: `echo "…" | amp` starts interactive mode, using stdin as the first message.
- Execute mode can also take stdin: `echo "…" | amp -x` (no argument to `-x`).

**Interactive vs non-interactive controls**

- Interactive mode is the default (`amp` with no args).
- Non-interactive mode is explicitly `-x/--execute`.
- For programmatic "multi-turn over stdin" (still non-interactive from a UI perspective), use `--stream-json-input`.

**Human-readable vs machine-readable output**

- Human-readable output:
  - Interactive TUI: default `amp`.
  - Execute mode prints the final assistant message as plain text.
- Machine-readable output:
  - `--stream-json` emits "one JSON object per line" on stdout (system/user/assistant/result events). It requires `--execute`.
  - `--stream-json-input` changes stdin semantics so you can feed structured user messages (and keep the process alive until stdin closes and the assistant finishes).
  - `--stream-json-thinking` includes thinking blocks but extends schema and is "not Claude Code compatible".

**Options related to resuming previous sessions**

- Amp's unit of "session" is a thread (thread id like `T-...`). The streaming JSON interface exposes `session_id` in events and in the final `result` object.
- You can continue an existing thread via `amp threads continue …`, including in combination with `--execute` and `--stream-json`.
- Amp threads are also stored server-side and accessible via the web UI; thread data explicitly includes user messages, model outputs, tool results, and attachments.

**Options specifying which model will be used**

- There is no direct model flag: the **agent mode** chooses the model, system prompt and tool set. The modes are `low`, `medium`, `high`, `ultra` and `claude-code`, plus any mode a plugin registers; `smart`, `rush` and `deep` are deprecated.
- `-m`/`--mode <value>` sets the mode at startup (case-insensitive, a plugin mode by key or label); in the TUI the command palette (`Ctrl+O`) switches it. `--features fast,plaid,pro` and `--fast` adjust the selected mode.
- Sources: <https://ampcode.com/docs/models-and-subagents> and the local `amp --help` (build 0.0.1794369644-gb4be3c), checked 2026-12-04.

**Concrete examples**

```bash
# 1) Interactive TUI
amp
```

```bash
# 2) Single-shot non-interactive execution (plain text)
amp -x "List markdown files in the current directory. Output filenames only."
```

```bash
# 3) Programmatic integration with streaming JSON (single-turn)
amp --execute "what is 3 + 5?" --stream-json
```

```bash
# 4) Programmatic multi-turn conversation over stdin (stream-json + structured input)
# NOTE: Amp exits only after BOTH: (a) assistant is done and (b) stdin is closed.
# (So keep stdin open while you still want to send message objects.)
cat <<'JSONL' | amp -x --stream-json --stream-json-input
{"type":"user","message":{"role":"user","content":[{"type":"text","text":"what's 2+2?"}]}}
{"type":"user","message":{"role":"user","content":[{"type":"text","text":"and now add 7 to that"}]}}
JSONL
```

### Support for custom hooks

**Status: plugin events, no configuration hooks.** The editor-settings
`amp.hooks` array is obsolete: the current documentation does not describe it
and the installed binary does not contain the string. Hooks are **TypeScript
plugins** run with Bun:

- **Files:** `.amp/plugins/*.ts` (project) and `~/.config/amp/plugins/*.ts`
  (user). `amp plugins show-docs` prints the plugin API.
- **Events** (`amp.on(event, handler)`): `session.start`, `tool.call` (its
  handler returns a decision: allow, reject or modify the call),
  `tool.result`, `agent.start`, `agent.end`, `changes.prompt`.
- `--plugin-ready-timeout` bounds how long Amp waits for plugins to load.
- Plugins also register commands (`amp.registerCommand`), custom agents
  (`amp.createAgent`) and agent modes (`amp.registerAgentMode`).

Sources: <https://ampcode.com/docs/customize/plugins> and the local
`amp plugins show-docs` (build 0.0.1794369644-gb4be3c), checked 2026-12-04.

**Implication for Agent Time Travel:** Agent Harbor does not install an Amp
plugin. The supervisor pattern stays the robust one: launch Amp in
`--execute --stream-json --stream-json-input`, parse the JSONL events and run
the snapshot routine at each tool completion in the supervising process.

### How to skip the initial onboarding screens on first launch of the agent?

**Status: DOCUMENTED**

Amp's docs explicitly support non-interactive environments by providing the access token via environment variable:

- Set `AMP_API_KEY` to your Amp access token for "non-interactive environments (e.g. scripts, CI/CD pipelines)".

In addition, Amp documents that the CLI stores credentials on disk (see "Credentials" section below). Pre-populating the secrets file is a reasonable way to avoid an interactive login prompt in automated tests, but the secrets file format is not fully specified in the official manual; a third-party integration guide shows an example mapping format (keyed by URL).

### Checkpointing (point-in-time restore of chat + filesystem)

**Status: NO official checkpointing; message-level restore semantics available**

**Does Amp have official checkpointing?**

Amp does not present an "explicit checkpoint ID" system in the CLI docs (no "checkpoint create/list/restore" commands are documented in the manual sections reviewed).

**What Amp does have (closest equivalent): message-level restore semantics**

Amp documents an **Edit & Undo** behaviour: editing a prior message "automatically reverts any changes the agent made after that message". In the CLI, you navigate to prior messages with `Tab` to edit.

**Scope and granularity**

- Scope is "changes the agent made", not a guaranteed full filesystem snapshot. That wording strongly implies it only reverts edits Amp performed (and is not necessarily aware of out-of-band changes you or other processes made).
- Granularity is effectively "per message" (the restore point is an earlier message in the thread).

**Restore semantics**

- User action: edit an earlier message; Amp reverts later agent changes as part of that edit workflow.
- There is also mention of reverting individual file changes via an `N files changed` indicator in the UI.

**Operational notes**

Because this is not documented as a full snapshot system, you should not assume it can restore:

- files created/edited outside Amp tools,
- non-file resources (DB state, external services),
- or exact repo state unless your app enforces it (e.g., by running Amp in a controlled worktree or container).

### Session continuation (conversation resume)

Amp's "session" is a **thread**:

- Threads are stored and synced via Amp Server; server-side thread data includes conversation, tool results, and attachments.
- The streaming JSON interface includes a `session_id` (example shows `T-...`) and the final `result` object also includes the same `session_id`.

**How to resume the latest/specific session**

- Resume/continue by thread ID with `amp threads continue …`. The manual explicitly shows combining this with `--execute --stream-json`.

**What is persisted**

- Officially, the server persists the thread contents.
- Locally, Amp also maintains local thread history (as part of "Amp Client" responsibilities), but the precise CLI cache rules are not fully specified in the official manual.

### Where are chat sessions stored?

You need to think about **two storage planes**:

**Server-side (authoritative)**

- Amp Server stores conversations ("threads") in its PostgreSQL database (used for thread syncing, storage, sharing, auditing).

**Client-side (local cache / files)**

- Official doc (security reference) explicitly states:
  - VS Code extension caches thread history in VS Code `globalStorage`.
  - Amp CLI stores credentials in a secrets file path (see "Credentials").
- Reverse-engineered (community) evidence indicates Amp CLI stores thread JSON files locally under the XDG data directory:
  - Default: `$XDG_DATA_HOME/amp/threads/T-*.json`
  - Fallback: `~/.local/share/amp/threads/T-*.json`

For Windows, the same reverse-engineering code explicitly handles Windows `file:///C:/…` URIs, but it does not hardcode the Windows threads directory path. The official security reference _does_ provide Windows-style credential path conventions (`%USERPROFILE%\.local\share\amp\secrets.json`), which strongly suggests a parallel `%USERPROFILE%\.local\share\amp\threads\` layout—however, treat that specific directory inference as "likely" rather than guaranteed unless you verify on a Windows machine.

### What is the format of the persistent chat sessions?

**Server-side export formats**

- Amp exposes thread content in multiple ways (e.g., threads can be retrieved as Markdown via endpoints according to a community extraction; also the web UI shows threads). Treat server-side export format as implementation-dependent.

**Local CLI thread cache (reverse-engineered)**

A community parser (built to ingest Amp logs) documents an "observed" JSON format for `T-*.json` thread files. Key fields include:

- top-level: `v`, `id` (`T-...`), `created`, optional `title`, `env.initial.trees[0].uri`, `messages` array
- each message: `role` (`user`/`assistant`), `messageId`, `content` blocks (text/tool_use/etc)

Minimal illustrative snippet (structure only; fields may vary by version):

```json
{
  "v": 123,
  "id": "T-12345678-1234-1234-1234-1234567890ab",
  "created": 1766934709176,
  "title": "optional",
  "env": { "initial": { "trees": [{ "uri": "file:///path/to/project" }] } },
  "messages": [
    {
      "role": "user",
      "messageId": 0,
      "content": [{ "type": "text", "text": "Hello" }]
    },
    {
      "role": "assistant",
      "messageId": 1,
      "content": [{ "type": "text", "text": "Hi!" }]
    }
  ]
}
```

**Would it be easy to trim a session to a point in time?**

If your CLI thread cache is indeed one JSON file per thread with a `messages` array, "surgical trimming" is conceptually straightforward: remove entries after index _N_. However, you should expect:

- versioning changes (`v` field, additional metadata),
- potential cross-references (message IDs, tool results),
- and possible server reconciliation issues if the CLI syncs local changes back to the server.

So trimming is feasible for _local replay experiments_, but risky as a production technique unless you validate against the specific Amp version you ship.

### Reverse‑engineering policy for session formats

Because the on-disk thread/session format is not fully documented in the official manual, the safest approach is to treat formats as **versioned, best-effort, and subject to change**, and to keep per-version fixtures in your repo.

A concrete, low-risk reverse-engineering workflow aligned with how Amp appears to store thread logs:

- Create a minimal thread locally (two user turns, no external tools) using `amp --execute --stream-json` so you can capture the `session_id` deterministically from stdout.
- Locate the corresponding local file by searching for the thread ID under the inferred default directory:
  - `$XDG_DATA_HOME/amp/threads/` or `~/.local/share/amp/threads/` on Linux.
- Back up the original `T-*.json`, then:
  - inspect whether it matches the reverse-engineered "messages array" layout,
  - try trimming the messages array,
  - relaunch Amp and confirm whether the CLI can still load/continue the thread.
- Keep these as per-version integration tests, because Amp's own docs emphasise rapid iteration and "no backcompat, no legacy features" in product philosophy (meaning formats may evolve).

### How to run the agent with a set of MCP servers?

**Status: DOCUMENTED**

Amp supports MCP (Model Context Protocol) servers in three main ways: **CLI add**, **settings files**, and **runtime CLI override**.

**CLI: add MCP servers**

- Local stdio-style server:
  ```bash
  amp mcp add context7 -- npx -y @upstash/context7-mcp
  ```
- Remote URL-based server:
  ```bash
  amp mcp add linear https://mcp.linear.app/sse
  ```

Amp states MCP server definitions use `command/args/env` for local servers and `url/headers` for remote servers.

**Config file: global and workspace**

- Global settings file location by OS:
  - macOS/Linux: `~/.config/amp/settings.json`
  - Windows: `%USERPROFILE%\.config\amp\settings.json`
- Workspace settings: `.amp/settings.json` in your project directory (merged with global settings when you run `amp` in that workspace).

**Configuration schema example** (officially shown in the manual, including `${VAR_NAME}` interpolation):

```json
{
  "amp.mcpServers": {
    "playwright": {
      "command": "npx",
      "args": ["-y", "@playwright/mcp@latest", "--headless"]
    },
    "linear": {
      "url": "https://mcp.linear.app/sse"
    },
    "sourcegraph": {
      "url": "${SRC_ENDPOINT}/.api/mcp/v1",
      "headers": { "Authorization": "token ${SRC_ACCESS_TOKEN}" }
    }
  }
}
```

**Runtime: pass MCP servers without persisting config**

Amp documents a `--mcp-config` flag that can be used with `-x` to specify an MCP server "without modifying your configuration file", e.g.:

```bash
amp --mcp-config '{"everything":{"command":"npx","args":["-y","@modelcontextprotocol/server-everything"]}}' \
  -x "What tools are available to you?"
```

**Project-scoped vs global, and trust**

- Loading order (highest precedence first):
  1. CLI flags (`--mcp-config`)
  2. User/workspace config (`amp.mcpServers`)
  3. Skills (loaded only if not already configured above)
- Workspace MCP trust: MCP servers in `.amp/settings.json` require explicit approval; Amp documents `amp mcp approve <server-name>` and mentions `amp mcp doctor` reporting "awaiting approval".
  This matters for TUI automation: if you rely on workspace-scoped MCP config, your integration must either drive that approval flow or prefer `--mcp-config`/global settings (which "do not require approval").

### Credentials

> **Researched 2026-10-23** against Amp CLI **0.0.1792022479-ge66e24** (the `amp` binary in the
> Nix store; npm `@sourcegraph/amp` ships the same Bun single-file executable, so there is no
> readable source). Method: the strings and bytecode constants of the binary, and the real
> binary run in a throw-away `HOME`/`XDG_*` with `AMP_URL` pointed at a local fake server that
> logged every request. The only request to a real Amp host was the anonymous
> `GET https://ampcode.com/api/auth/oauth-config`; no real login was performed.

**Logins.** Amp has one identity of its own, the **Amp account**, with two credential forms.
Subscriptions of other vendors are linked **to the Amp account on Amp's servers**, not to the
CLI:

| Login                                                                                                       | How the CLI obtains it                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | Stored as                                                                                                                                                                                                                                                                                                                      | Refresh token rotates?                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Hosts                                                                          |
| ----------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------ |
| Amp account, OAuth (`amp login`, the default)                                                               | `GET {AMP_URL}/api/auth/oauth-config` → `{clientID, apiURL, defaultLoginMethod:"oauth", deviceLoginPath, cliCodeRedemption}`; production answers `clientID` `client_01JNSEYM3V0J5AXK4YXNXRXTGP`, `apiURL` `https://authapi.ampcode.com` (WorkOS User Management). RFC 8628 device grant: `POST {apiURL}/user_management/authorize/device` `client_id=…`, poll `POST {apiURL}/user_management/authenticate` `grant_type=urn:ietf:params:oauth:grant-type:device_code` (form-encoded); the user confirms at `{AMP_URL}/auth/cli/device?user_code=…`. A loopback browser variant also exists (`/auth/cli/authorize?challenge=…` → `/callback`, code redeemed at `/api/auth/cli-redeem`). | `~/.local/share/amp/secrets.json`, mode `0600`: `apiKey@<server>` holds the **WorkOS access token** (a JWT, used as the bearer), `oauth-refresh-token@<server>` the refresh token; `accounts.json` beside it holds the non-secret account list (`userID`, `email`, `serverURL`, `sessionID`) and the active account per server | **Yes**. Refresh is `POST {apiURL}/user_management/authenticate` `grant_type=refresh_token&refresh_token=…&client_id=…`; the answer's `refresh_token` replaced the stored one on every refresh in the fake-server run (`RT_1`→…→`RT_5` over three commands). Amp's own messages "OAuth refresh token was rotated by another process" and `invalid_grant` → "re-login required" show it treats the previous token as dead; WorkOS documents that refresh tokens "may be rotated after use". | `ampcode.com` (`/api/auth/*`), `authapi.ampcode.com` (device and token grants) |
| Amp account, API key (legacy login, `AMP_API_KEY`)                                                          | When `/api/auth/oauth-config` is absent the CLI runs the legacy flow: it opens `{AMP_URL}/auth/cli-login?authToken=<random>&callbackPort=<port>` and receives (or is pasted) an API key. `AMP_API_KEY` in the environment takes precedence over saved accounts. Key shapes the binary recognises: `sgamp_user_…`, `sgamp_sa_…` (service account), `sgamp_git_user_…`                                                                                                                                                                                                                                                                                                                  | `secrets.json` `apiKey@<server>`; or the environment                                                                                                                                                                                                                                                                           | No refresh token: a static key                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `ampcode.com`                                                                  |
| ChatGPT Plus/Pro (`amp config model-providers add-chatgpt-subscription`; the site's "Sign in with ChatGPT") | **Server-side.** The CLI only opens `{AMP_URL}/settings/model-routing?add=chatgpt` ("Complete linking your ChatGPT subscription in your browser"). The binary contains **no** OpenAI OAuth client id, no `auth.openai.com` and no `chatgpt.com`: Amp's servers run the OpenAI sign-in and keep the token. The docs add that "Sign in with ChatGPT also signs you in to Amp", so one ChatGPT account maps to one Amp account (`--legacy` links without that).                                                                                                                                                                                                                          | Nothing on the device                                                                                                                                                                                                                                                                                                          | Not observable from the device (held by Amp)                                                                                                                                                                                                                                                                                                                                                                                                                                               | Device: `ampcode.com` only. Amp's servers call OpenAI                          |
| SuperGrok / X Premium+, Claude, Cursor subscriptions; BYOK provider keys and routers                        | Also **server-side** "model provider" connections (`amp config model-providers …`; binary enums `grok-subscription`, `model_provider_claude_sub`, `model_provider_cursor_sub`, `model_provider_openai_chatgpt`, `model_provider_xai_grok`). Router keys (OpenRouter, Vercel, Cloudflare, Bedrock, `opencode-go`, custom URL) are uploaded to Amp (`setModelProviderKeySecret`).                                                                                                                                                                                                                                                                                                       | Nothing on the device after upload                                                                                                                                                                                                                                                                                             | Not observable                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `ampcode.com`                                                                  |
| Claude Code mode                                                                                            | Amp embeds the Claude Agent SDK and runs the locally installed Claude Code (`amp-claude-agent-v1`; "Claude Code Not Found"), so this mode uses **Claude Code's own login** on the device, not an Amp credential. Amp's "Claude Usage: Subscription Only" setting limits Claude subscription use to this mode.                                                                                                                                                                                                                                                                                                                                                                         | Claude Code's store ([Claude-Code.md](Claude-Code.md))                                                                                                                                                                                                                                                                         | As Claude Code                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | As Claude Code (`api.anthropic.com`, `platform.claude.com`)                    |

**Amp has no device-side ChatGPT sign-in.** Unlike OpenCode, Amp never holds an OpenAI token on
the device, so there is no client id, flow or `chatgpt.com` call to compare with Codex: the
model call is made by Amp's thread actor on Amp's servers.

**Where model traffic goes.** All of it goes to Amp: the CLI calls `ampcode.com/api/internal?…`,
`/api/thread-actors` (answering a per-thread `wsToken`) and `/api/user-actor-credentials`, then
opens the RivetKit thread gateway WebSocket on the same origin (`/actors/gateway/...`; see
[§ Agent Harbor](#agent-harbor-stored-accounts-and-the-remote-llm-proxy) and
[Amp-Recording-Notes.md](Amp-Recording-Notes.md)). The device's long-lived credential is the
bearer on the `ampcode.com` HTTP API; the WebSocket carries the short-lived `wsToken` minted from
it. `static.ampcode.com` serves update checks and notices (no credential).

**Server selection.** `AMP_URL` (or `amp.url` in settings, persisted by `amp login`) selects the
server; every secret is keyed by it (`apiKey@<url>`), so one file holds logins for several servers.
The binary links `libsecret` but the observed run on Linux used `secrets.json`.

**TLS and proxy.** Amp is a Bun single-file executable: Bun honours `HTTPS_PROXY` and
`NODE_EXTRA_CA_CERTS` (strings present in the binary).

**OAuth tokens for MCP.** For remote MCP servers using OAuth, the manual states OAuth tokens are
stored in `~/.amp/oauth/` and refreshed automatically.

```yaml
# ah:credentials
kind: rotating-oauth # the OAuth login; an API key (sgamp_…) is static-key
native_paths: ['~/.local/share/amp/secrets.json', '~/.local/share/amp/accounts.json']
auth_modes: ['oauth_subscription', 'device_code', 'api_key']
rotation: true # WorkOS refresh at authapi.ampcode.com
reuse_detection: unknown # Amp treats a rotated-away token as invalid_grant
headless_token: AMP_API_KEY
token_lifetime: null
subscription_backed: true # Amp credits; ChatGPT/Grok/Claude subscriptions are linked server-side
multi_executor: per-executor # the OAuth login; an API key is shareable
```

#### Agent Harbor: stored accounts and the remote LLM proxy

Implemented for gap G6 of [Remote-LLM-Proxy-Coverage.md](../Remote-LLM-Proxy-Coverage.md):

- `AMP_API_KEY=sgamp_… ah credentials add amp [NAME]` stores an Amp API key (or prompts for it
  without echo on a terminal): static and shareable, the recommended fleet credential.
  `ah credentials import amp [NAME]` reads `secrets.json` for the server (`AMP_URL`, else
  `https://ampcode.com/`): an API key anywhere; the OAuth login only on the remote LLM proxy
  host, which takes it into custody with the WorkOS `clientID` and `apiURL` the server's
  `oauth-config` names, refreshes it with the form-encoded grant above (the access token's JWT
  `exp` is the deadline), and retires that server's two `secrets.json` entries after a per-file
  confirmation, keeping the other servers' entries and the original file under a
  `.retired-by-agent-harbor-<timestamp>` name
  ([CLI/credentials.md § add / import](../CLI/credentials.md#ah-credentials-add--import)).
- In remote mode the device's Amp runs with the placeholder `AMP_API_KEY` (an exported key is
  replaced and an exported `AMP_URL` removed), so it never refreshes and holds no Amp secret. The
  relay forwards `ampcode.com` and `authapi.ampcode.com` to the proxy for Amp sessions only; the
  proxy presents the account's key or current access token as `Authorization: Bearer` on
  `ampcode.com`, the thread gateway WebSocket's upgrade included (below). `static.ampcode.com` is
  tunnelled from the device without a credential.
- Real-binary check (0.0.1792022479-ge66e24, Linux, `amp -x` through `ah agent start`): on an
  API key and on a held OAuth login, every request Amp made (`POST /api/internal`,
  `/api/telemetry`, `/api/thread-actors`) reached the simulated `ampcode.com` with the proxy
  host's credential; no placeholder or exported key reached it, no Amp secret was on the device,
  and no credential-bearing host was tunnelled around the proxy. Amp then opened the gateway
  WebSocket on `ampcode.com` through the relay and the proxy, which cannot reach the simulator
  over a WebSocket (its WebSocket upstream trusts the public web PKI only, and the simulator
  refuses upgrades), and exited non-zero with "WebSocket connection failed": **no turn completes
  through the proxy** (G6 stays open on it).
- The gateway WebSocket, observed against a local fake server: whatever `rivetEndpoint` the
  `POST /api/thread-actors` answer names (with `threadId`, `wsToken`, `ownerUserId`,
  `threadVersion`, `poolName`), Amp dials its own server's origin,
  `{AMP_URL}/actors/gateway/threadActor/websocket/?rvt-namespace=default&rvt-method=get&rvt-key=<threadId>&rvt-skip-ready-wait=true`
  (through `HTTPS_PROXY`, a `CONNECT` to the server's host), with no `Authorization` header and
  subprotocols `rivet`, `rivet_encoding.bare`, `rivet_skip_ready_wait` and
  `rivet_conn_params.<URL-encoded JSON: wsToken, clientApplication, interactiveClient, transport
"json-rpc">`. The socket carries JSON-RPC 2.0 text frames: `ping`/`pong` heartbeats every five
  seconds (a missing `pong` closes it with 4000 "Pong timeout" and Amp creates a new thread), then
  the client's `executor_connect` (`clientId`, `handshakeSeq`, `capabilities`, `executorType`
  `local-client`). An error answer rejects the handshake; a result alone does not complete it
  (it waits for the thread actor's own messages, `executor_connected`, `message_added`,
  `agent_state`, …). Their schemas are not recoverable from the binary, which embeds Bun bytecode
  without source, so the thread actor (Amp's server-side agent loop) is not simulated.
- The WorkOS `apiURL` of an imported OAuth login must be an `https` origin on the server's host or
  a subdomain of it, fetched over TLS only and checked on every use, because the proxy host sends
  the refresh token there; only accounts of the production server are presented on `ampcode.com`.

### Settings and config paths

- CLI configuration file (global) by OS:
  - macOS: `~/.config/amp/settings.json`
  - Linux: `~/.config/amp/settings.json`
  - Windows: `%USERPROFILE%\.config\amp\settings.json`
- Workspace settings file: `.amp/settings.json` inside the project directory.
- Enterprise managed settings (admin-enforced overrides) by OS:
  - macOS: `/Library/Application Support/ampcode/managed-settings.json`
  - Linux: `/etc/ampcode/managed-settings.json`
  - Windows: `C:\ProgramData\ampcode\managed-settings.json`

### Credential switching

Cross-agent design, methods M1-M6 and the decision rules: [Credential-Switching.md](Credential-Switching.md) (ACS-AREQ1); protocol and record format: [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md).

**Native login rewritten:** `~/.local/share/amp/secrets.json` (`apiKey@…`, `oauth-refresh-token@…`), which every pinned version reads; Amp 0.0.1792022479 adopts it as a "legacy" account in `accounts.json` and keeps logins made since in `accounts/secrets.json`. **Routing:** `HTTPS_PROXY` + `NODE_EXTRA_CA_CERTS`. **Sessions:** `amp -x` and the TUI (its welcome pages answered). Amp's turn runs on Amp's servers over a thread gateway WebSocket the probe does not emulate; the measured requests are its credentialed HTTP API calls (`POST /api/thread-actors`, `/api/user-actor-credentials`).

Measured with `just probe-agent-credential-switch-versions` (every pinned version) and `just probe-agent-credential-switch-methods` (the default version and the versions installed on the measuring host); records in `agent-credential-switching/amp.jsonl`. Cells: the account the retries carried (`B` = the new login; "kept A (n retries)" = every retry carried the old one), or for _next turn_ the account of the session's next turn after the switch; "turn failed" when the agent gave up the turn; in parentheses what else the run showed (a refresh grant, a revocation). Faults are the agent's retryable status, `401`, and none (next turn).

| Versions                                        | native-file, 503                | native-file, 401                | native-file, next turn |
| ----------------------------------------------- | ------------------------------- | ------------------------------- | ---------------------- |
| 0.0.1782120930-g64087b                          | no retry (turn failed)          | no retry (turn failed)          | kept A                 |
| 0.0.1785701947-g840756 – 0.0.1792022479-ge66e24 | kept A (3 retries), turn failed | kept A (3 retries), turn failed | kept A                 |

| Versions                                        | second-session-login, 503       | second-session-login, 401       | second-session-login, next turn | ui-login, 503      | ui-login, 401      |
| ----------------------------------------------- | ------------------------------- | ------------------------------- | ------------------------------- | ------------------ | ------------------ |
| 0.0.1782120930-g64087b                          | no retry (turn failed)          | no retry (turn failed)          | kept A                          | kept A (4 retries) | kept A (4 retries) |
| 0.0.1790820109-g3273db – 0.0.1792022479-ge66e24 | kept A (3 retries), turn failed | kept A (3 retries), turn failed | kept A                          | kept A (4 retries) | kept A (4 retries) |

Measured 2026-10-26.

**What the runs show:**

- No version re-reads its login for a retry of a `503` or `401` or for the session's later requests. Amp 0.0.1782120930 (the dev shell's, outside the window) does not retry a failed thread creation at all. "Turn failed" is expected: the turn needs the gateway.
- **UI login** (`/login` while the turn is pending): no login dialog opens.
- **Second-session login** (`amp login`, which asks "Do you want to log in again?" and then runs the device grant): stores the new account beside the old one and makes it active; the running session keeps the old login (its bundle says "The login account changed. Run amp login in a new terminal.").
- **Programmatic:** none; `amp account switch` changes the active saved account, as the second-session login does.

**Selected strategy:** Every measured version: **M6**.

**Needs a real test account:** A turn over the real thread gateway; the browser approval of `amp login`.

### Agent Harbor Output Options Mapping

Amp's "official integration surface" for a TUI supervisor is:

- `amp` for interactive TUI
- `amp --execute/-x` for single-shot, plain text output
- `amp --execute --stream-json` for machine-readable JSONL events
- `--stream-json-input` for programmatic multi-turn via stdin
- `amp threads continue ...` to resume a previous thread, often paired with `--stream-json` for structured logging

**Mapping Table**

| AH Options                    | Agent Native Option                                                                                                       | Notes                                                                                                                               |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `--output-format=text`        | (default) `amp`                                                                                                           | Full interactive terminal UI.                                                                                                       |
| `--output-format=basic-text`  | `amp -x/--execute "<prompt>"`                                                                                             | Single-shot execution: prints last assistant message and exits.                                                                     |
| `--output-format=json`        | **No documented "single JSON at end" flag**; use `--stream-json` and capture only the final `{"type":"result",...}` event | Amp's documented structured output is JSONL streaming; your wrapper can convert the final `result` event into a single JSON object. |
| `--output-format=stream-json` | `amp --execute --stream-json`                                                                                             | Native JSONL events; one JSON object per line on stdout. Requires `--execute`.                                                      |
| `--non-interactive`           | `--execute/-x`                                                                                                            | Non-interactive by design (single-shot). For multi-turn automation, add `--stream-json-input` and keep stdin open.                  |

**Supported Combinations**

| Output Format | Output Flavor | Non-Interactive | Supported | Fallback                                                                                                                               |
| ------------- | ------------- | --------------- | --------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| text          | native        | no              | ✓         | –                                                                                                                                      |
| basic-text    | native        | no              | ~         | If "basic-text" means "no TUI", use `--execute`. If a caller insists on multi-turn, switch to `stream-json-input` and render yourself. |
| json          | native        | yes             | ~         | Emulate: run `--stream-json` and emit only the final `result` event as one JSON object.                                                |
| stream-json   | native        | yes             | ✓         | –                                                                                                                                      |

### Known issues and quirks

- **Team-focused**: Designed for team collaboration with shared threads and workflows
- **No token constraints**: Unlimited token usage (significant differentiator)
- **Cody successor**: Official replacement for Cody Free/Pro/Starter
- **Autonomous operation**: Can handle complex, multi-step tasks independently
- **Thread-based interaction**: Uses conversation threads for context management
- **Multi-platform**: CLI, VS Code extension, and browser access
- **July 2025 launch**: Relatively new platform, may have evolving features
- **Available in nix-ai-tools**: Included in numtide/nix-ai-tools flake

**Additional quirks relevant to Agent Harbor integration**

- **Billing behaviour in execute mode**: Amp explicitly notes that execute mode (`amp -x`) consumes paid credits only (not ad-supported free-tier credits), because ads cannot be shown in non-interactive contexts. This matters for automated tests and CI usage.
- **`--stream-json` requires `--execute`**; it "cannot be used standalone". Also, `--stream-json-input` requires `--stream-json`, and `--stream-json-thinking` implies `--stream-json`.
- **Multi-turn process lifecycle**: with `--stream-json-input`, Amp will only exit once both the assistant is done and stdin is closed—this is critical for preventing hung processes in your supervisor.
- **Workspace MCP trust prompts**: MCP servers in `.amp/settings.json` require explicit approval (`amp mcp approve …`). If you're driving Amp from your own TUI without a human present, prefer `--mcp-config` or global settings, or implement an approval bootstrap step.
- **Credential storage is file-based for the CLI**: the secrets file path is explicitly documented; you should treat it as sensitive material in any diagnostics bundle your app collects.
- **Threads exist both locally and on the server**: Amp Server stores threads in a database for sharing and auditing, while the CLI appears to cache thread JSON files locally (reverse-engineered). This duality means your integration should treat `session_id` (thread id) as the stable identifier, not any particular local file path.

### Skill Files

Amp discovers skill files in `~/.config/agents/skills/`, `~/.agents/skills/`,
`~/.config/amp/skills/`, `.agents/skills/` (the project and its parents),
`.claude/skills/`, `~/.claude/skills/`, `~/.claude/plugins/cache/`,
`amp.skills.path`, Personal and Workspace skill repositories, and built-ins.
The first skill found with a given `name` wins. A skill may declare
`mcpServers` (or ship a sibling `mcp.json`). Source:
<https://ampcode.com/docs/customize/skills>, checked 2026-12-04.

Agent Harbor's `supports_skills()` returns `true` for Amp. The launcher
writes each skill to `<home>/.config/amp/skills/<name>/SKILL.md`; with
`--use-desktop-skill` that is `.config/amp/skills/desktop-automation/SKILL.md`.
The Extensions translator's facets for Amp are: skills **supported** at
`.agents/skills/<name>/SKILL.md`, MCP servers **supported** through
`amp --mcp-config` (the flag is in the local `amp --help`, build
0.0.1794369644-gb4be3c, checked 2026-12-04).

### Commands, instructions and permissions

- **Commands:** Amp has no file-based slash commands; skills are its
  user-invocable prompts, and plugins add command-palette entries.
- **Instructions:** `AGENTS.md`, falling back to `AGENT.md` or `CLAUDE.md`
  per directory, from the cwd up to `$HOME`; `~/.config/amp/AGENTS.md`,
  `~/.config/AGENTS.md`; `@path` includes; an included file with `globs:` or
  `paths:` frontmatter loads only after a matching file is touched.
  `AMP_IGNORE_GUIDANCE_FILES` excludes files. Source:
  <https://ampcode.com/docs/customize/agents-md>, checked 2026-12-04.
- **Permissions:** `amp.permissions` rules `{tool, matches, action:
allow|ask|reject|delegate, to, context}`, managed with `amp permissions
add|list|test|edit`; `amp.tools.disable`/`enable`;
  `amp.dangerouslyAllowAll` (user scope only). Source:
  <https://ampcode.com/docs/cli/settings>, checked 2026-12-04.

## Capabilities

Amp can perform complex autonomous tasks:

- Read entire repositories
- Generate test files
- Refactor large modules
- Document code
- Create new components
- Step-by-step reasoning (like a junior developer)

## Research Status

This document has been populated from research. Key items documented:

- Command-line interface (execute mode, streaming JSON, multi-turn)
- Custom hooks (TypeScript plugin events; `amp.hooks` is obsolete)
- Onboarding bypass via `AMP_API_KEY`
- Checkpointing (message-level Edit & Undo; no full snapshot)
- Session continuation via `amp threads continue`
- Chat session storage (server + local XDG paths)
- Thread format (reverse-engineered JSON structure)
- MCP server configuration (CLI, config files, `--mcp-config`)
- Credentials and settings paths
- Agent Harbor output options mapping

**Verification recommended** (hands-on testing):

1. Run `amp --help` to confirm the flags match this document (`--mode` confirmed on build 0.0.1794369644-gb4be3c)
2. Validate local thread cache paths and format on your Amp version
3. Test `--mcp-config` and workspace MCP approval flow
4. Confirm `AMP_API_KEY` behaviour in CI

**Note**: Amp is available in the nix-ai-tools flake and has been added to Agent Harbor's flake.nix.

## Installation

```bash
# Via nix-ai-tools flake (already in Agent Harbor flake.nix)
nix run github:numtide/nix-ai-tools#amp

# Within Agent Harbor dev shell (after flake update)
amp
```

## Integration with Agent Harbor

**Available in flake.nix**: Yes, via `nix-ai-tools.packages.${system}.amp`

**Binary name**: `amp`

**Priority**: High - official Cody successor with team features and no token limits

**Documentation status**: CLI, authentication, session management, hooks, and MCP support are documented above. Hands-on verification recommended for your Amp version.

## Live-upgrade declaration

The per-agent part of [Live-Upgrades.md § Session Activity, Checkpoints and Restart Capture](../Live-Upgrades.md#session-activity-checkpoints-and-restart-capture)
(fields defined in its § Per-agent declarations). "Verified" means observed on
real traffic; "assumption" means not yet observed, to be verified by LU-M5
with the version probe and tests that `RecoveryCapability`
([Agent-Session-Supervision.md §6](../Agent-Session-Supervision.md#6-versioned-recovery-capability-contract))
records for each version range.

| Field              | Declaration                                                                                                                                                                                                                                                                                           |
| ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `resume`           | `amp threads continue <thread-id>`; the id is the stream-JSON `session_id`. AH has an `AmpAgent` (`crates/ah-agents/src/amp.rs`) and `AgentSoftware::Amp`, but no `AgentType` arm, so no resume argv is built.                                                                                        |
| `quit`             | unknown.                                                                                                                                                                                                                                                                                              |
| `idle_prompt`      | unknown.                                                                                                                                                                                                                                                                                              |
| `turn_end_report`  | none: Amp has no configuration hooks (only TypeScript plugin events), and `agent.end` was not seen to fire in the TUI.                                                                                                                                                                                |
| `sub_agent_report` | unknown.                                                                                                                                                                                                                                                                                              |
| `background_store` | unknown; threads are stored on Amp's servers.                                                                                                                                                                                                                                                         |
| `watcher_classes`  | unknown.                                                                                                                                                                                                                                                                                              |
| `rearm`            | unmeasured: a turn runs against the scenario mock when the scenario declares a role for it, but `amp threads continue` reads the thread back from the server, and the mock keeps no threads ([evidence](../evidence/live-upgrades-lu-m5/resume-behavior.md#amp-00179313123-2026-11-08-not-measured)). |
| `resume_behavior`  | unmeasured: blocked in the lab (see rearm); not recorded as false.                                                                                                                                                                                                                                    |
| `draft`            | —                                                                                                                                                                                                                                                                                                     |
| `quirks`           | no `AH_AMP_BINARY` override.                                                                                                                                                                                                                                                                          |
| `tested_versions`  | none.                                                                                                                                                                                                                                                                                                 |
