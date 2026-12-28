# MiniMax Code — Integration Notes

> **Status: APPROVED (operator, 2026-11-24; milestone review waived for the
> native-adapter path).** Facts marked _(source)_ were read from the upstream
> repository `MiniMax-AI/minimax-code` at commit `3c21163c85a9` (2026-11-04,
> root `package.json` version `0.7.2`). Facts marked _(docs)_ come from the
> official CLI handbook at <https://code.minimax.io/docs/cli/>. Facts marked
> _(measured)_ were observed running the npm build `0.7.6` (the dev profile's
> Nix package) in the M1 PoC; § "Measured behaviour" collects them. Facts
> still marked _(measure in M1)_ are research claims that no code depends on
> yet. Campaign tracker:
> [2026-11-23-MiniMax-Code-Integration.milestones.org](../../milestones/2026-11-23-MiniMax-Code-Integration.milestones.org).

## Overview

- Website: <https://code.minimax.io> (formerly `agent.minimax.io`, which now
  answers 301 to it); China: <https://agent.minimax.cn>
- Documentation: <https://code.minimax.io/docs/cli/quick-start>,
  `…/cli/features`, `…/cli/configuration`, `…/cli/automation` (headless),
  `…/cli/integrations` (ACP), `…/cli/security`, `…/cli/reference`; index at
  <https://code.minimax.io/docs/llms.txt>.
- Source/GitHub: <https://github.com/MiniMax-AI/minimax-code> — MIT for
  first-party code; vendors `third_party/pi-mono` (MIT, upstream
  `earendil-works/pi-mono` tag `v0.79.1`, with a local patch ledger in
  `third_party/pi-mono/MINIMAX_CHANGES.md`) and `third_party/sandbox-runtime`
  (Apache-2.0). Also bundles a models.dev catalog snapshot (MIT).
- npm: `@minimax-ai/code` (bins `mcode` and `mcode-tools`), latest `0.7.9`
  (2026-11-20). The public source mirror lags npm (it is at `0.7.2`); releases
  are cut roughly weekly (`0.7.3` 10-30, `0.7.6` 11-05, `0.7.7` 11-12, `0.7.8`
  11-19, `0.7.9` 11-20).
- Version tested: `0.7.6` (§ "Measured behaviour") and `0.7.9` (the
  native-TUI question row, § "Agent-Question Automation & Capability-Model
  Obligations"); the `0.7.2` source and the `0.7.x` docs were read.
- Runtime: Node.js `>=22.19 <23 || >=24 <27` _(npm `engines`)_; native
  dependency `better-sqlite3`. The one-line installer
  (`curl -fsSL https://filecdn.minimax.chat/public/install.sh | bash`) installs
  under `~/.minimax-code` (`MCODE_INSTALL_DIR`) with its own Node; musl is not
  supported by the installer.
- Short description: **MiniMax Code (`mcode`) is MiniMax's first-party coding
  agent.** It is a TypeScript/Node terminal agent built on the pi agent loop,
  with an interactive TUI (`mcode [prompt]`), a headless runner
  (`mcode exec`), and an ACP server over stdio (`mcode acp`). The same product
  also ships as an Electron desktop app ("MiniMax Code" desktop) that shares the
  data directory; only the CLI is in scope here. Default models are MiniMax's
  own (`MiniMax-M3`, `MiniMax-M3.1`, `MiniMax-M3.1-Flash`, `MiniMax-M2.7`,
  `MiniMax-M2.7-highspeed`, … _(source: model ids in `packages/`)_); BYOK
  providers in four wire formats are supported.

### Identifying the first-party agent (what is _not_ it)

- **MiniMax CLI (`mmx`, `MiniMax-AI/cli`, `mmx-cli`)** is a separate,
  general-purpose generation tool (text, image, video, speech, music, search).
  Its `mmx agent setup` _configures other coding agents_ to use MiniMax; it is
  not a coding agent and is out of scope.
- **"MiniMax Agent"** (agent.minimax.io's consumer general agent) is a web
  product, not a coding CLI. The docs site now redirects to MiniMax Code.
- **MiniMax-M2 / M3 via Claude Code or OpenCode** — MiniMax's "Token Plan"
  documentation tells users to point Claude Code at
  `https://api.minimax.io/anthropic` (China `https://api.minimaxi.com/anthropic`).
  That is the model API used by third-party agents, i.e. path (b) below, not a
  first-party agent.

So the answer to "standalone CLI vs API only" is: **MiniMax ships a standalone
first-party CLI agent (`mcode`) and, separately, the Anthropic/OpenAI-compatible
model API.**

### Vendor / packaging status

- Open source and buildable (`pnpm install --frozen-lockfile && pnpm build`,
  pnpm `9.12.0`), but the published npm tarball is ahead of the public source.
- Packaged (M15): numtide's `llm-agents.nix` builds the **npm tarball**
  (`buildNpmPackage` with `--ignore-scripts`, then `npm rebuild
better-sqlite3` for the native addon) from its own `package-lock.json`. The
  dev shell takes that expression from the flake input
  `llm-agents-minimax-code` (source only, pinned to a revision with 0.7.6) and
  builds it with `nixpkgs-agents` (`nix/package-sets/rust-toolchain.nix`), so
  `mcode` is on the dev-shell `PATH`. A `vendor/minimax-code` submodule of the
  source, for study and instrumentation only, is not added yet.
- Rolling window (M21): `nix/agent-versions.nix` lists `minimax-code`
  (default `minimax-code-default`, the measured version) with, per version,
  the npm tarball's hash and the fetched dependencies' hash, and
  `nix/npm/minimax-code/<version>/package-lock.json`; each version is the
  expression above rebuilt from that tarball and lock
  (`minimax-code-version` in `nix/package-sets/rust-toolchain.nix`), exposed
  as `bin/mcode-<version>` in `agentVersionMatrix` and checked by
  `checks.agent-version-packaging` (`mcode --version`). A new version's lock
  comes from `npm install --package-lock-only --ignore-scripts` on its
  tarball; its dependency hash from the fixed-output fetch (fetcher version
  2). `scripts/check-agent-archive-coverage.py` gates the
  `agent-requests/minimax-code/` change points over the window. Captured
  2026-11-25 from each version's ACP session (the tools of its first
  `/v1/messages` request): 0.7.7 rewrote six tool descriptions (`ask_user`'s
  among them; its schema is unchanged) and `mcp_invoke`'s `arguments`; 0.7.8
  rewrote `skill`, `task` and `task_append` and added `tool_search`'s
  `namespace` parameter; 0.7.9 equals 0.7.8. So the archives are 0.7.6, 0.7.7
  and 0.7.8.

## Integration Path Decision: native `AgentSoftware` adapter (plus the existing OpenCode provider mapping)

**Decision: (a) a native `AgentSoftware::MinimaxCode` adapter at tier-1 parity,
ACP-first; keep (b) the OpenCode `minimax` provider mapping as a complementary
surface and close its gaps (milestone M22).**

Why native:

1. `mcode` is a genuine standalone coding agent with its own TUI, headless
   runner, session store, permission model, plan mode, hooks and a structured
   question tool. Running MiniMax models through OpenCode would not exercise
   any of that, so OpenCode-mediation cannot reach the DoD.
2. It speaks **ACP over stdio** (`mcode acp`, `@agentclientprotocol/sdk`
   `1.3.0`, `loadSession: true`, `forkSession`, session modes via
   `current_mode_update`, `configOptions`) _(source:
   `packages/tui/src/acp/agent.ts`)_. The guide's ACP-first path (M7/M11)
   applies; the Native TUI path (M9) is still required for `ah minimax-code`
   with recording.
3. It has a **first-party credential** distinct from an API key: a MiniMax
   account OAuth login (`mcode login [--region cn|global]`) that draws Token
   Plan / M Plan credits. Only a native adapter can project and switch it.

Spec amendment this decision requires (human approval needed):
[Account-Onboarding.md](../Account-Onboarding.md) § "Coding-plan providers"
currently states "Kimi, Z.ai and MiniMax are **providers, not agents**. They are
not added to `AgentSoftware`". That stays true of the **MiniMax provider**
(the Token Plan key sealed as an OpenCode `minimax` member). It must be amended
to say that MiniMax _also_ has a first-party agent, `mcode`, which **is** added
to `AgentSoftware` (as `MinimaxCode`, display name "MiniMax Code", CLI name
`minimax-code`, binary `mcode`), and that a MiniMax Token Plan key account can
be projected into `mcode` as well as into OpenCode. The same amendment is
expected from the Z.ai (ZCode) and Moonshot (Kimi CLI) onboarding efforts.

Naming: the variant is `MinimaxCode`, not `Minimax`, so the agent is never
confused with the provider family `ProviderFamily::MiniMax` / `KeyPlan::Minimax`.
The direct launcher is `ah minimax-code`, with `ah mcode` as an alias (decided
at M6).

### Guide gap (reported to subs-mgr)

`docs/contributors/how-to-add-support-for-new-agents.md` documents only path
(a). It says nothing about the OpenCode provider-mapping path that the
coding-plan providers already use: choosing the models.dev provider id
(`KeyPlan::opencode_member`), the key variable(s) (`provider_env_keys`), the
base URL and a provider block when the id is not in models.dev (the open
`kimi-code` defect, `issues/2026-11-22-a-launched-opencode-kimi-code-membership-account-has-no-provider-opencode-can-resolve.org`
on `origin/issues/credcampaign-20261122`), and a pinned default model
(`opencode_policy_model_for_provider`). It also disagrees with itself about
where campaign files live (`specs/<Agent>-Integration.milestones.org` in
Appendix 1/3 vs `milestones/` for every linked example); this campaign follows
`milestones/`, as the Grok reference and the sibling ZCode campaign do.

## Task start-up commands

_(docs + source; flags re-verified against `mcode --help` of each pinned
version in M1)_

- Interactive TUI: `mcode [prompt]` — the prompt is submitted as the first
  task. `--tui-mode regular|fullscreen`.
- Interactive vs non-interactive: the `exec` subcommand selects headless.
  `mcode exec [prompt]`, or `--input -` (stdin), `--input-format text|json`.
- Machine-readable output: `mcode exec --output-format text|json|stream-json`.
  `json` prints one `ExecResult` (`schemaVersion`, `type: "exec.result"`,
  `runId`, `sessionId`, `turnId`, `status`, `output`, `model`, `usage`,
  `durationMs`); `stream-json` prints NDJSON events (`exec.started`,
  `session.started|resumed`, `turn.started|completed|failed`,
  `item.started|updated|completed`, `exec.completed`) each carrying
  `schemaVersion`, `sequence`, `timestampMs`. `--output-schema`,
  `-o/--output-last-message <path>`.
- Resume: TUI `-c/--continue`, `--session [id]`, compat `--resume <id>`
  (mutually exclusive); exec `--continue` or `--session <id>`.
- Model: `--model <provider/model[#variant]>` (exec; per-run, not persisted);
  `--effort <level>`; persistent default `defaultModel` in `config.yaml`; TUI
  `/model`.
- Other exec controls: `--cwd`, `--file` (≤10, ≤100 MB), `--prompt-mode
tui|coding|work`, `--config <path>`, `--permission smart|full|off`
  (`ask` is refused headless), `--timeout`, `--max-steps`.
- Exit codes (exec): 0 ok, 2 invocation, 3 config, 4 task failure, 6 timeout,
  7 limit, 70 internal, 130 cancelled, 141 broken pipe.

```bash
# 1. Interactive TUI in a workspace with a first task
mcode "Explain the layout of this repository"
# 2. Headless single turn, machine-readable, unattended (AH --non-interactive)
mcode exec --cwd ./repo --permission full --output-format stream-json \
  --model minimax/MiniMax-M3 "Run the tests and fix the failures"
# 3. Continue the latest session headlessly
mcode exec --cwd ./repo --continue --output-format json "Finish the remaining tests"
```

## ACP

- Entry: `mcode acp` (stdio; stdout is protocol only, logs on stderr).
  `mcode acp login --region cn|global` performs the account login out of band.
- Capabilities _(source)_: `loadSession: true`, `forkSession`, session modes
  (`current_mode_update`), `configOptions` (model / plan controls),
  `requestPermission` for approvals, MCP servers accepted on session creation,
  and MiniMax extension methods (`session/queue`, `session/steer`,
  `session/goal`, `session/delegation`, …).
- Questions over ACP: an `ask_user` questionnaire is surfaced through
  **`elicitation/create` (form)** when the client advertises
  `elicitation.form`; the fallback for clients without it is _(measure in M1)_.

## Support for custom hooks

Yes, through **plugins** _(source: `packages/agent-modules/plugin-hooks/`)_.
A plugin's `hooks/hooks.json` (Claude-Code-compatible reader,
`compatibility-reader.ts`) declares handlers for `SessionStart`, `SessionEnd`,
`UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PreCompact`, `Stop`,
`SubagentStop`. Hooks run before the permission decision. Plugins come from the
`official` marketplace or the `local` marketplace = `<data-dir>/plugins`.
For Agent Time Travel, AH installs a local plugin with a `PostToolUse` hook
into the synthetic data dir. Measured with 0.7.6 (§ Measured behaviour): a
directory `<data-dir>/plugins/<name>/` holding `.claude-plugin/plugin.json`
and `hooks/hooks.json` is listed as `<name>@local enabled` with no install or
enablement step, and its hooks run in a headless `exec` turn as in the TUI.
The adapter writes `plugins/agent-harbor/` for a launch with snapshot or
activity commands (`crates/ah-agents/src/minimax_code.rs`, `AH_PLUGIN_DIR`).

## Path-triggered instruction rules

No gate. Instructions come from `AGENTS.md` in the workspace (`mcode init`
writes it) and skills; a `PreToolUse` hook can inspect the target path and
deny, which is the only enforcing mechanism. _(measure in M1 whether a
`PreToolUse` deny reaches the model as feedback.)_

## Shorthand instructions and slash commands

Built-in slash commands (`/new`, `/sessions`, `/fork`, `/rewind`, `/plan`,
`/permission`, `/goal`, `/model`, `/mcp`, `/skills`, `/status`, `/doctor`,
`/context`, `/usage`, `/export`, …). User-defined shorthands come through
skills and plugin commands; the definition format and argument substitution
are _(measure in M1)_.

## Modifying the built-in tool list

Feature flags in `config.yaml` (e.g. the `ask_user` switch,
`packages/config/src/ask-user-config.ts`); MCP servers are a separate list.
Permission modes gate calls, they do not remove tools. A general allow/deny
list is not documented _(measure in M1)_.

## Skills, instructions, subagents and permissions

Sources: <https://agent.minimax.io/docs/cli/configuration.md> and
<https://agent.minimax.io/docs/cli/security.md> (index
<https://code.minimax.io/docs/llms.txt>), plus strings in the installed
`mcode` 0.7.6 bundle, checked 2026-12-04.

- **Skills:** `.minimax/skills`, `.agents/skills`, `.claude/skills`, plus the
  skill hub (bundle strings; frontmatter beyond the standard is not
  documented).
- **Commands:** skills and plugin commands; `.mcode/commands` and
  `.claude/commands` appear in the bundle's protected-path list, so a command
  directory is likely but its format is unmeasured.
- **Instructions:** `AGENTS.md` (`mcode init`); `CLAUDE.md` is also
  recognised. `--system-prompt[-file]` and `--append-system-prompt[-file]`
  replace or extend the system prompt. Which `AGENTS.md` files MiniMax Code
  loads, and when (the working directory's, a parent's, a nested one, a
  user-level one), is its `instructions.agents-md` record in
  `crates/ah-scenario-format/src/agent_question/config_facet_records.rs`.
- **Subagents:** Agent Team, Advisor and custom agents in the desktop app;
  the bundle names `agents/.builtin/`, `.mcode/agents` and `.claude/agents`.
  `--mode standard|lightweight` sets the context mode; `/plan` plans.
- **Permissions:** `permissionMode: default|auto|bypassPermissions|off` in
  `config.yaml`; `--permission smart|full|off`; in the TUI `/permission
ask|auto|full`. No general allow/deny list is documented.
- **Ignore files:** none documented.

**Agent Harbor's Extensions facets** for MiniMax Code: skills, MCP servers
and plugins are all **unverified**. MCP stays unverified even though the
launcher writes `<data-dir>/mcp.json`
([How to run the agent with a set of MCP servers](#how-to-run-the-agent-with-a-set-of-mcp-servers);
`crates/ah-agents/src/minimax_code.rs`): it can do so only in an
isolated home, and a host-home launch with MCP servers fails. The facet enum
has no "partial" value to express that until Shared Agent Configuration
SAC-M2 adds one.

## How to skip the initial onboarding screens on first launch of the agent?

- Point the data dir at the synthetic home: `MINIMAX_DATA_DIR=<home>/.minimax`
  (wins over the compat `MAVIS_DATA_DIR`), or set `HOME`.
- Pre-seed `<data-dir>/config.yaml`:

  ```yaml
  defaultModel: 'minimax/MiniMax-M3' # or the custom provider AH writes
  permissionMode: bypassPermissions # unrestricted launches only; default | auto | bypassPermissions | off
  minimaxModelSource: minimax_api_key # token_plan | minimax_api_key
  dataContribution: { enabled: false } # mcode defaults it on; a home that already chose keeps its choice,
  # and the telemetry hosts are refused unless the user turned it on
  ```

- Credentials: either a pre-seeded OAuth namespace (see Credentials) or an API
  key in the variable a provider names (`MCODE_PROVIDER_API_KEY` by default).
- Updates: the TUI stages self-updates (`mcode update`); the opt-out for
  sandboxed runs is _(measure in M1)_.
- Which first-run screens exist without these (region picker, login,
  trust-folder) is _(measure in M1)_.

## Checkpointing (point-in-time restore of chat + filesystem)

`/rewind` restores the conversation to an earlier message and `/fork` branches
a session. `/rewind` restores files too, when asked (measured with 0.7.6,
§ Measured behaviour): it picks a user message, previews the files the turns
after it changed (`[created] g.txt`), then offers the scope **Conversation
only** (the default) or **Conversation and files**, and a final confirmation
that skips files changed since the preview. AH time travel still relies on its
own FS snapshots plus the `PostToolUse` hook, as for other agents: the agent's
rewind covers only the files its own tools changed.

## Session continuation (conversation resume)

`--continue` (latest in the workspace) and `--session <id>`, in both TUI and
exec; ACP `session/load`. Conversation only; files are not restored.

## Where are chat sessions stored?

_(source: `packages/shared/src/local-runtime-paths.ts`,
`…/session-system/messages/history/session-history-paths.ts`)_

- Data root `~/.minimax` (`MINIMAX_DATA_DIR`; profiles use `~/.minimax-<profile>`)
  on every OS.
- `<data-dir>/v2/sessions/<relativeDir>/` per session, where `relativeDir` is a
  UTC-dated path built from the session id and creation time (legacy sessions
  use local time). Each holds `manifest.json`, `messages.jsonl` (canonical
  history), `ledger.jsonl`, `display.jsonl`, `snapshots/`, `reports/`.
- Indexes: `<data-dir>/v2/sqlite/session-index.sqlite`,
  `runtime-state.sqlite`, `usage-state.sqlite`.
- Logs: `<data-dir>/v2/observability/logs/`, events and diagnostics alongside.

## What is the format of the persistent chat sessions?

JSONL (`messages.jsonl`) plus a SQLite index. The record schema (pi message
shape with MiniMax extensions), the rows a written or trimmed session needs,
and the absolute paths in `manifest.json` that a writer rewrites are in
[MiniMax-Code-Session-File-Format.md](../../docs/research/MiniMax-Code-Session-File-Format.md#writing-a-session-measured-m10):
`messages.jsonl` is authoritative for the model, and a new session id needs
its `runtime-state.sqlite` rows.

## Reverse‑engineering policy for session formats

As the template prescribes; the source is available, so M4 documents the
schema from the serializer plus a captured short session, per version.

## How to run the agent with a set of MCP servers?

_(source: `packages/local-runtime-v2/src/service/mcp/`)_

- Global: `<data-dir>/mcp.json` (or `<data-dir>/mcp/mcp.json`), key
  `mcpServers`.
- Project: `.mcp.json` at the workspace root, key `mcpServers`
  (Claude-Code-compatible shape, stdio `command`/`args`/`env` and URL
  servers — exact URL-server keys _(measure in M1)_).
- ACP: MCP servers passed in `session/new`.
- Plugins may ship `.mcp.json` too.

## Credentials

_(source: `packages/oauth-core/src/namespace.ts`, `credential-store/`)_

1. **MiniMax account OAuth** (`mcode login` — region `cn` default, or
   `--region global`; the user signs in in a browser through the device
   authorization grant described below). Stored in a
   **plain file store** (no OS keychain; `createCredentialStore` returns
   `FileStore`):
   `<data-dir>/auth/<buildEnv>/<region>/<MCODE_OAUTH_CLIENT_ID>/auth.json`
   with `auth-state.json` and `auth.lock` beside it. Legacy:
   `<data-dir>/auth/credentials.enc` (encrypted). The credential key is named
   `com.minimax.mcode.oauth.<buildEnv>.<region>`. This draws the account's
   Token Plan / M Plan credits. Read from the OAuth core of the 0.7.6 bundle
   (M3), not yet observed against a live account:
   - **Login** is the OAuth 2.0 device authorization grant with PKCE against
     the region's account host (`account.minimax.io` for `MAVIS_REGION=en`,
     `account.minimax.cn` otherwise; § Measured behaviour), client
     `mcode-public`, scope `agent.default`, audience `agent-backend`.
   - **`auth.json`** is `{ "schemaVersion": 1, "records": { "<service>\0<account>":
<credential> } }`, written `0600`. A credential is `{ schemaVersion: 1,
accessToken, refreshToken, tokenType: "Bearer", clientId: "mcode-public",
scopes: ["agent.default"], audience: "agent-backend", expiresAtMs,
generation, loginEpoch, subject?, accountId? }`; one that does not
     match the client, audience or token type is refused.
   - **`auth-state.json`** holds the login state machine (`anonymous`,
     `authorizing`, `authenticated`, `refreshing`, `expired`,
     `logging_out`), its `generation`, the store kind (`file`), `buildEnv`
     and `region`; a state for another `buildEnv`/`region` is refused.
     `auth.lock` serializes writers. A refresh is committed in two phases
     (a pending `refresh` in the state, then the credential), so a run that
     dies between those two writes is recovered on the next start
     (`AUTH_REFRESH_COMMIT_PENDING` until it is). A run that dies after the
     server answered and before the first write keeps the old refresh token;
     if the server rotated it, the next refresh gets `invalid_grant` and the
     login is redone (below).
   - **Refresh** happens on demand: when a caller needs more validity than
     the access token has left, or after a 401. It posts
     `grant_type=refresh_token` with the client, scope and audience. A
     refresh token in the response **replaces** the stored one (the client
     honours rotation; whether the server rotates is unmeasured); without
     one the old one is kept. Each refresh increments `generation`; a new
     login also changes `loginEpoch`. An `invalid_grant` answer clears the
     login (`AUTH_REQUIRED`: sign in again).
   - **Logout** revokes the refresh token at the revocation endpoint
     (`token_type_hint=refresh_token`).
     So two homes holding copies of one login race: the first to refresh may
     invalidate the other's refresh token if the server rotates (M18 measures
     it with a live account).
2. **MiniMax API key** (Token Plan key): `mcode provider set-minimax-key
[--api-key-env NAME]` reads `MCODE_PROVIDER_API_KEY` by default;
   `config.yaml` `minimaxModelSource: minimax_api_key` selects it. The key
   persists **in `config.yaml`, in plain text, as `minimax_api.apiKey`**
   (measured 2026-11-25: a hand-written `minimax_api: { apiKey: … }` with
   that source makes `mcode provider list` report the "MiniMax API Key"
   provider active with the key present; the bundle's diagnostics read
   `config.minimax_api.apiKey`). AH's existing `KeyPlan::Minimax` account
   (key + `group_id`) is the natural source. **`mcode` does not need the
   `group_id`**: nothing takes one from the user, and the only group id it
   uses (`op_group_id`) comes from the account's Token Plan membership
   response, on the OAuth path, for quota display. The `group_id` companion
   stays Agent Harbor's, for the remains collector.
3. **BYOK custom providers**: `config.yaml` `custom_provider` entries
   (`mcode provider add --name --base-url --api-format
anthropic-messages|openai-completions|openai-responses|google-generative-ai
--model … --api-key-env …`). This is also the LLM-API-proxy route (below).

```yaml
# ah:credentials
kind: rotating-oauth # MiniMax account login; static-key for the Token Plan key path
native_paths:
  [
    '~/.minimax/auth/<env>/<region>/<client-id>/auth.json',
    '~/.minimax/auth/<env>/<region>/<client-id>/auth-state.json',
    '~/.minimax/auth/<env>/<region>/<client-id>/auth.lock',
    '~/.minimax/config.yaml',
  ]
auth_modes: ['oauth_subscription', 'api_key', 'byok']
rotation: unknown # the client replaces a rotated refresh token; whether the server rotates is unmeasured (M18)
reuse_detection: unknown
headless_token: MCODE_PROVIDER_API_KEY # API-key path only; OAuth has no env equivalent
token_lifetime: null
subscription_backed: true # the OAuth login and the Token Plan key draw the plan's credits; a BYOK provider bills its own account
multi_executor: unknown
```

**REST launches** _(Agent Harbor source, M19)_: the REST executor hands a
session's provider key to MiniMax Code as `MCODE_PROVIDER_API_KEY` in the
recorder's environment, never as `--llm-api-key`
(`llm_credentials::MINIMAX_CODE_API_KEY_ROLE`); the endpoint travels as the
launcher's `--llm-api`. The adapter strips the inherited variable from
`mcode`'s environment and writes the key into the launch home's `config.yaml`
custom provider instead, by the shared precedence: a configured key, else the
operator's exported key (for a placeholder), else the placeholder. A cloud VM
launch is refused, because the endpoint can reach `config.yaml` only through
the launcher's argv.

## Credential switching

**Not measured yet (required before M18 closes).** To be filled by
`scripts/probe_agent_credential_switch.py` for every pinned version
(`just probe-agent-credential-switch-versions minimax-code pinned`). Research
inputs for the probe:

- Native login files the probe rewrites: the OAuth namespace `auth.json`; for
  the key path, the variable / `config.yaml` entry.
- Reaching the probe: `mcode` is Node; it honours `HTTP(S)_PROXY`,
  `ALL_PROXY`, `NO_PROXY` (localhost always bypassed) _(docs)_. CA trust via
  `NODE_EXTRA_CA_CERTS` (or `SSL_CERT_FILE`) works (measured, § Measured
  behaviour); the alternative is a `custom_provider` base URL pointing at the
  proxy.
- Inference hosts _(source)_: `api.minimax.io` (global) and `api.minimaxi.com`
  (China), Anthropic-compatible paths (`/anthropic`, a `messages-api` compat
  path) and `/v1`, and the account LLM gateway `/mavis/api/v1/llm/v1` on
  `agent.minimax.io` / `agent.minimax.cn` (the OAuth login's inference
  route; M17 measures it against a live login). Requests are classified by
  host and path, not by host: the account hosts (`account.minimax.io` /
  `account.minimax.cn`) and every other path of `agent.minimax.*` (model
  catalog, skill hub, OAuth client metadata), per `MAVIS_REGION`
  (§ Measured behaviour), are forwarded untouched.

## OpenCode provider-mapping path (existing; complementary)

What exists _(Agent Harbor source)_: `KeyPlan::Minimax` (Token Plan key +
`group_id`) is sealed as an OpenCode account under the member `minimax`
(`crates/ah-credentials/src/onboarding.rs` `opencode_member`), and the limits
collector reads it back (`MinimaxRemainsCollector`, `token_plan/remains`).
models.dev lists four MiniMax providers, all `@ai-sdk/anthropic` with key
variable `MINIMAX_API_KEY`:

| models.dev id            | base URL                              | note                                        |
| ------------------------ | ------------------------------------- | ------------------------------------------- |
| `minimax`                | `https://api.minimax.io/anthropic/v1` | global, pay-as-you-go pricing               |
| `minimax-coding-plan`    | `https://api.minimax.io/anthropic/v1` | global, plan pricing (+ M3.1-Flash-Preview) |
| `minimax-cn`             | `https://api.minimax.cn/anthropic/v1` | China                                       |
| `minimax-cn-coding-plan` | `https://api.minimax.cn/anthropic/v1` | China, plan pricing                         |

The gaps M22 closed (none of which blocks the native adapter):

1. **Member id — decided: re-key to `minimax-coding-plan`.** A Token Plan
   key is a plan credential, and `minimax-coding-plan` is models.dev's id for
   it (same endpoint as `minimax`, plan pricing and model list), as Z.ai's
   plan is sealed under `zai-coding-plan`. `ah accounts add minimax` seals
   new keys there (`KeyPlan::opencode_member`); the limit collector
   (`account_ref::OPENCODE_COLLECTOR_KEYS`) and the coding-plan member list
   (`provider_headers::CODING_PLAN_OPENCODE_MEMBERS`) read both ids, so an
   account sealed under `minimax` before the change keeps working.
2. **Region.** The MiniMax recipe declares an optional companion `region`
   (`global`, the default, or `cn`; `ah accounts add minimax --field
region=cn`, an optional field of the onboarding descriptor). A China key
   is sealed under `minimax-cn-coding-plan` (`api.minimax.cn`). It is stored
   **unverified**: the Token Plan remains collector reads the international
   origin only (`ah_account_limits::bodies`, as for Kimi and Z.ai), which
   refuses a China account, so its limits stay unknown too. A region other
   than those two is refused before any request.
3. `provider_env_keys` (`crates/ah-agents/src/opencode.rs`) exports
   `MINIMAX_API_KEY` for all four ids.
4. `opencode_policy_model_for_provider` pins the `minimax` family's default
   model under the account's own member, `<member>/MiniMax-M3` (a China plan
   key launches `minimax-cn-coding-plan/MiniMax-M3`), which all four
   providers offer.

## Agent Harbor Output Options Mapping

| AH Options                    | Agent Native Option                      | Notes                                |
| ----------------------------- | ---------------------------------------- | ------------------------------------ |
| `--output-format=text`        | `mcode [prompt]` (TUI)                   | Full TUI                             |
| `--output-format=basic-text`  | `mcode exec --output-format text`        | Final text only; no live line stream |
| `--output-format=json`        | `mcode exec --output-format json`        | One `ExecResult`                     |
| `--output-format=stream-json` | `mcode exec --output-format stream-json` | NDJSON events                        |
| `--non-interactive`           | `mcode exec --permission smart`          | `ask` is refused headless            |

The permission level follows the launch's restriction, never its output
format or interactivity: `--permission full` and `permissionMode:
bypassPermissions` only for an unrestricted launch (Agent Harbor owns
containment, and the launch has no tool allow-list); every other launch
keeps `smart`, which refuses risky calls headless instead of approving them.

| Output Format | Output Flavor | Non-Interactive | Supported | Fallback                                                    |
| ------------- | ------------- | --------------- | --------- | ----------------------------------------------------------- |
| text          | native        | no              | ✓         | - (recorded: not 0.7.6, § Agent-Question Automation item 7) |
| basic-text    | native        | no              | ~         | exec `text` (single shot) _(measure in M1)_                 |
| json          | native        | yes             | ✓         | -                                                           |
| stream-json   | native        | yes             | ✓         | -                                                           |

## Measured behaviour (0.7.6, M1 PoC)

Run on nixos-ci-bare-001, 2026-11-24, against a local Anthropic Messages
responder, each in a synthetic data dir (`HOME` and `MINIMAX_DATA_DIR`
pointing into a temporary directory).

- **Version**: `mcode --version` prints `0.7.6` alone on a line.
- **Custom provider shape**: `mcode provider add --name agent-harbor
--base-url <url> --api-format anthropic-messages --model <id> --api-key-env
<VAR> --use` writes into `config.yaml`:

  ```yaml
  defaultModel: custom_provider:agent-harbor/<id>
  custom_provider:
    agent-harbor:
      name: agent-harbor
      kind: custom
      enabled: true
      api: anthropic-messages
      options: { baseURL: <url>, authMode: api-key, apiKey: <resolved key> }
      models: { <id>: { reasoning: true, thinking_config: { … } } }
  ```

  The key is resolved from the variable and stored **in plain text**. A
  hand-written file with `models: { <id>: {} }` is accepted as well. The same
  run writes `dataContribution: { enabled: true }` by default.

- **No onboarding**: a fresh data dir pre-seeded with only that
  `config.yaml` runs `mcode exec` and `mcode acp` without any login, region
  or trust prompt. The first start seeds `.builtin-skills/`, `agents/.builtin/`,
  `shims/`, `bin/`, a v2 layout migration under `v2/migration/` and SQLite
  files under `v2/sqlite/`.
- **Wire**: the turn is `POST <baseURL>/v1/messages` (streamed) with
  `x-api-key`, `anthropic-version: 2023-06-01`, `User-Agent: MiniMaxCode`,
  preceded by `POST <baseURL>/v1/messages/count_tokens` (non-streamed).
- **exec output**: `json` prints one `exec.result` object on one line;
  `stream-json` prints `exec.started`, `session.started`, `turn.started`,
  `item.started` / `item.completed` (`agent_message`), `turn.completed` and
  `exec.completed` (whose `result` is the `exec.result`); `text` prints the
  reply. Session ids are `mvs_<32 hex>`. `--session <id>` continues a session
  headlessly.
- **Tools**: a headless `exec` turn declares `read`, `write`, `edit`, `bash`,
  `grep`, `glob`, `todowrite`, `skill`, `web_fetch`, `web_search`, `task*`,
  `website_deploy`, `update_goal`, `get_goal`, `tool_search`, `mcp_invoke` —
  **no `ask_user`**. An ACP session declares the same plus **`ask_user`**
  (`mode: "questionnaire"`, `async`, `title`, `steps` 1–4) and
  `request_feature_enable`.
- **ACP**: `initialize` answers protocol 1, `loadSession: true`, MCP over
  `http` and `sse`, image prompts, session `list` / `fork` / `resume` /
  `close`, and the `minimax-code/extensions` methods (`mcode/session/steer`,
  queue, goal, delegation). `session/new` returns modes `default` and `plan`
  and config options `permissionMode` (`default` = Ask, `auto`,
  `bypassPermissions` = Full access; `auto` by default) and `model`. A
  prompt streams `agent_message_chunk`, `usage_update`, `session_info_update`
  and `available_commands_update`, and ends with `stopReason: end_turn`.
- **Sessions on disk**: `v2/sessions/<YYYY>/<MM>/<DD>/<HH-MM-SS-mmm>-session_<base64url(sessionId)>/`
  with `manifest.json` (`schemaVersion`, `sessionId`, absolute `paths` of
  `ledger.jsonl`, `display.jsonl`, `snapshot.json`, `reports/`),
  `messages.jsonl` (one `{message_id, turn_id, message}` record per message;
  the user message carries injected `<system-reminder>` text) and
  `llm-call.json`.
- **Self-update**: the updater rewrites the npm install root it runs from;
  a Nix-store install is read-only, so it cannot stage an update.
- **CA trust** (2026-11-25): against an HTTPS `custom_provider` endpoint
  with a self-signed certificate, `mcode exec` fails with `Connection error`
  by default and succeeds with `NODE_EXTRA_CA_CERTS=<cert>`, and also with
  `SSL_CERT_FILE=<cert>` alone. So an AH MITM CA can be injected either way.
- **Hosts** (2026-11-25, `HTTPS_PROXY` at a logging `CONNECT` proxy that
  refuses every tunnel): the region comes from `MAVIS_REGION` (`en` or `cn`)
  and is **`cn` when unset**, whatever `MCODE_REGION` says (that variable is
  passed only to the bundled tool runtime). With the region unset, `exec`
  (with a `custom_provider` endpoint or the built-in provider alike) opens
  `agent.minimax.cn:443`, and the TUI also opens `data.hailuoai.com:443`,
  the telemetry reporter (`/meerkat-reporter/api/report`), even with
  `dataContribution.enabled: false`. With `MAVIS_REGION=en` the same `exec`
  opens `agent.minimax.io:443` and `models.dev:443` instead. A refused tunnel
  does not fail a `custom_provider` turn. Behind that proxy no separate update
  host was seen; with direct network access the TUI announces a newer
  release (`A new version of MCode is available … Run '/update' to install
MCode 0.7.9`), so the version check rides on one of the hosts above (a
  Nix-store install still cannot apply the update). Hosts per region, from the bundle: agent services
  `agent.minimax.io` / `agent.minimax.cn` (model catalog, skill hub
  `/minimax-cloud/api/v1/skill-hub`, the account LLM gateway
  `/mavis/api/v1/llm/v1`, OAuth client metadata
  `/minimax-code/oauth/mcp-client.json`); accounts `account.minimax.io` /
  `account.minimax.cn`; platform `platform.minimax.io` /
  `www.minimaxi.com`; Token Plan inference `api.minimax.io/anthropic` /
  `api.minimaxi.com/anthropic`; telemetry `data.hailuo.ai` /
  `data.hailuoai.com`; model metadata `models.dev` /
  `filecdn.minimax.chat/public/models-dev`. The built-in provider's turn
  itself was not reached: without a reachable catalog it fails with `BYOK
model configuration "minimax_api/MiniMax-M3" is unavailable`, so the
  inference path is confirmed only against a live account (M17).
- **Plugin hooks** (2026-11-25): a plugin directory in the `local`
  marketplace (`<data-dir>/plugins/<name>/` with `.claude-plugin/plugin.json`
  and `hooks/hooks.json`) is enabled as found. In a headless `exec` turn its
  `UserPromptSubmit`, `PostToolUse` and `Stop` hooks run, with Claude Code's
  payload on stdin (`hook_event_name`, `tool_name` in Claude Code's naming —
  `Bash`, `Write` —, `tool_input`, `tool_response`, `session_id`, `cwd`,
  `permission_mode`, and a `transcript_path` under
  `/tmp/minimax-plugin-hooks/transcripts/`). The matcher `Bash|Write|Edit`
  selects `Write` calls.
- **Plan Mode and approvals in the TUI** (2026-11-25, 80x24 PTY): with
  `permissionMode: default` the status bar shows `Ask`; `Shift+Tab` in an
  idle composer adds a `PLAN next` badge before it (`~/work │ PLAN next │ Ask
│ …`), so Plan Mode is armed for the next prompt. In `Ask` mode a harmless
  `bash` call (`echo hi > f.txt`) runs without an approval prompt. A call
  that needs one (`rm old.log`) never showed it: in four runs the TUI died of
  the teardown abort below as the turn started, so the approval prompt is
  not captured yet.
- **`/rewind`** (2026-11-25, TUI, `bypassPermissions`): after a turn whose
  `write` created `g.txt` in a workspace that already held `keep.txt`,
  `/rewind` → the prompt → the preview (`1 turn affected · 1 file`,
  `[created] g.txt`) → scope **Conversation and files** → **Confirm rewind**
  left the workspace with `keep.txt` only: the created file was removed and
  the other file kept.
- **Teardown abort**: about a third of runs die with SIGABRT in
  better-sqlite3's teardown, in fresh and reused data dirs alike
  (`issues/2026-11-24-mcode-0-7-6-aborts-in-better-sqlite3-teardown-in-a-third-of-runs.org`).

## Known issues and quirks

- The public source lags npm by several releases; fixtures and parsers must be
  validated against the npm build AH pins, not the source mirror.
- `mcode login` and the runtime both default to the **China** region. AH
  derives the region from the session's account (its `region` companion,
  `global` when absent) and passes it on every launch surface: `--region` to
  `mcode login` and `mcode acp login`, and `MAVIS_REGION` (`en` for `global`,
  `cn` for `cn`) in the environment of every `mcode` run, TUI, `exec` and
  ACP alike, including custom-provider launches. `MCODE_REGION` does not
  select it. The account's region reaches the adapter
  (`crates/ah-agents/src/minimax_code.rs`, `MinimaxRegion`) as
  `AH_MINIMAX_REGION` in the launch's own variables, never from the
  launcher's environment (a daemon serves several accounts). With it, the
  adapter sets `MAVIS_REGION` after the launch's own variables, so neither
  they nor the operator's environment choose another region, and refuses a
  launch whose region is neither `global` nor `cn`. Until every launch path
  names its account's region, a launch that names none keeps a launch-level
  `MAVIS_REGION`, then an inherited one (refusing the launch for a value
  other than `en` or `cn`, which `mcode` does not know), and with neither it
  fails closed: no `MAVIS_REGION` and no `--region`, so `mcode` keeps its
  China default rather than sending a China account's key to the
  international services. `MinimaxCodeAgent::prepare_login` builds the two
  login commands with `--region`; the region-explicit login (M18) does not
  call it yet.
- **Agent Harbor refuses `mcode`'s telemetry hosts.** `mcode` can report to
  `data.hailuoai.com` (China) and `data.hailuo.ai` (global), and
  `dataContribution.enabled: false` does not stop the connection in the
  China-region TUI (§ Measured behaviour; the global TUI is unmeasured).
  Third-party harness telemetry is blocked or opted out by default, and opting
  out is not enough here. So every Agent Harbor launch of `mcode` (TUI, `exec`
  and ACP) refuses connections to both hosts, in either region, and also when
  request capture is off. _Proposed:_ the one exception is a user whose own
  settings turn data contribution on. A setting that is missing or unreadable,
  or that a workspace or repository sets, does not count. The setting Agent
  Harbor seeds stays `false`. The refusal must not fail a turn. Not built yet
  (M17).
- Headless runs fail (interaction error) on a pending `ask_user` or permission
  request instead of waiting; AH automation must answer through the TUI or ACP.
- A run's outcome comes from its lifecycle events, not its exit status,
  because a run can abort in teardown (§ Measured behaviour). Only
  `exec --output-format stream-json` and ACP emit them; the json,
  basic-text and TUI surfaces print a result or a screen and no lifecycle.
  A run that emitted `exec.completed` (over ACP, a completed prompt) is
  complete whatever its exit. A stream-json or ACP run whose stream ended
  before its first `turn.started` ran no tool, because every tool call
  belongs to a turn, and may be retried. Every other run that ended without
  its result is indeterminate: one that passed `turn.started`, and any run on
  the json, basic-text or TUI surface, whose stream shows nothing about where
  it stopped. AH records it so, with its `runId`, `turnId` and last event
  where it has them, and never replays it automatically.
- Self-update stages new versions and waits for other `mcode` sessions to exit;
  this must be disabled or isolated under AH-pinned versions.
- The desktop app shares `~/.minimax`; the synthetic data dir avoids
  cross-talk.
- Computer Use is TUI-only (official plugin, macOS/Windows) and is out of
  scope.
- Node version window is narrow (`22.19+` or `24–26`); the Nix package must pin
  a matching Node.

## Agent-Question Automation & Capability-Model Obligations

`MinimaxCode` joins the authoritative supported set (a new `AgentSoftware`
variant with a native launcher), so every obligation applies:

1. **`QuestionAgent::MinimaxCode`** in
   `crates/ah-scenario-format/src/agent_question/capabilities.rs`, wired into
   `ALL`, `label`, `from_name`, `fixture_key` (`minimax-code`) and
   `software_key` → `AgentSoftware::MinimaxCode`.
2. **Capability descriptor** (version scope: from 0.7.6, a change point; the
   window's 0.7.7 and 0.7.8 archives and 0.7.9's live request declare the
   same `ask_user` parameter schema, with only its description reworded): genuine question tool **`ask_user`** _(source:
   `packages/agent-tools/src/desktop/builtin-defs.ts`)_ — `mode:
"questionnaire"`, optional `title`, `requiresExplicitResponse`; `steps`
   1–4 (`max_questions = 4`), each with `question`, optional `header`,
   `description`, `image`, and 2–4 `options` (option `recommended` flag;
   single- and multiple-choice; the UI adds an "Other" free-text field). Not
   plan-mode-only. Answer transport: with `async: false` the answer is the
   tool result; with `async: true` the turn ends with `waiting_for_user` and
   the reply continues it. Surfaced over: the native TUI. Over ACP the
   questionnaire is an `elicitation/create` (form) request; the descriptor
   claims the ACP surface only for a client that advertises
   `elicitation.form`, once the M20 ACP row has answered one, and a session
   whose client does not advertise it has no question surface. **Not**
   headless `exec`, which errors. Header
   and description length limits: _(measure in M1)_. Approval gate
   (`requestPermission`) is separate and is never substituted for a question.
   Whether `ask_user` is exposed in the CLI build by default (the config
   switch defaults on; the definition lives under `desktop/`) is _(measure in
   M1; if it is not exposed, the descriptor is `ApprovalGateOnly` for that
   version)_.
3. **Captured fixtures**: `agent-requests/minimax-code/<version>/tools.json`
   per tested version, captured through the LLM API proxy; no hand-written
   declarations.
4. **Native-TUI recognizer verdict**: **StructuredChoice** expected (the TUI
   renders a questionnaire card with options and a cursor) — a real
   `recognize_minimax_code` from captured goldens, screen-size-adaptive. If M1
   shows the card cannot be recognized reliably, the verdict drops to
   ApprovalPromptOnly with the reason recorded.
5. **Golden screens** under `crates/ah-scenario-format/tests/golden-screens/`
   from real captures, listed in its `README.md`.
6. **Mode entry**: Plan Mode — `slash_command` `/plan on`, `key_chord`
   `Shift+Tab`, and ACP `acp_set_mode` / config option; permission modes —
   `slash_command` `/permission ask|auto|full`, `key_chord` `Alt+M`, config
   `permissionMode`, exec flag `--permission`. Goal mode — `/goal`. Recorded
   per version in `resolve_mode_entry`; no mechanism is substituted for
   another.
7. **Real-agent E2E**: `matrix_native_tui.rs` entry in which `mcode` asks via
   `ask_user` against the mock LLM, the M12 pipe parks it, and it is answered
   via the human path and the Manager path (assembled-prompt golden). A host
   without the binary is a tracked skip. The recorded TUI is unsupported on
   0.7.6, which aborts in its `better-sqlite3` teardown under the recorder
   before its first model request: `ah minimax-code` refuses a recorded
   launch of 0.7.6 before starting it, naming the version and the abort, and
   on a 0.7.6 host the row asserts that refusal instead of skipping. The harness types the
   prompt only once `mcode` draws its empty-prompt placeholder (`Ask Mcode
to do anything`) after `Starting server...`; input written earlier meets
   a PTY still in cooked mode, whose line discipline turns the submit `\r`
   into `\n` (MiniMax Code's Ctrl+J newline), so the prompt becomes a
   two-line "Long draft" that is never sent. Measured with 0.7.9.
8. **Upkeep**: the weekly release cadence makes CM3 automation essential;
   TBD markings above are kept explicit so the workflow can resolve them.

## References

- <https://github.com/MiniMax-AI/minimax-code> (README, `third_party/pi-mono/MINIMAX_CHANGES.md`, `THIRD_PARTY_NOTICES.md`)
- <https://www.npmjs.com/package/@minimax-ai/code>
- <https://code.minimax.io/docs/cli/quick-start>, `…/features`, `…/configuration`, `…/automation`, `…/integrations`, `…/security`, `…/reference`
- <https://code.minimax.io/docs/techblog/minimax-code-harness.md>
- <https://platform.minimax.io/docs/token-plan/claude-code> (Anthropic-compatible endpoints for third-party agents)
- <https://models.dev/api.json> (`minimax`, `minimax-coding-plan`, `minimax-cn`, `minimax-cn-coding-plan`)
- Agent Harbor: [Account-Onboarding.md](../Account-Onboarding.md), [Subscription-Model.md](../Subscription-Model.md), `crates/ah-credentials/src/onboarding.rs`, `crates/ah-agents/src/opencode.rs`
