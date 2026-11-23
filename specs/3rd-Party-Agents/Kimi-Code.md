# Kimi Code — Integration Notes

<!-- cspell:ignore credcampaign highspeed -->

> **Status: DRAFT — awaiting human approval (Phase 1, M0).** Nothing in this
> document is implemented. Facts marked _(source)_ were read from the shipped
> 2.5.3 bundle (`@moonshot-ai/kimi-code`, `dist/main.mjs`, line numbers as of
> that build) on 2026-11-23; facts marked _(docs)_ come from Moonshot's
> documentation; facts marked _(measure in M1)_ are research claims the PoC
> must confirm before any code depends on them. Campaign tracker:
> [2026-11-23-Kimi-Code-Integration.milestones.org](../../milestones/2026-11-23-Kimi-Code-Integration.milestones.org).

## Overview

- Website: <https://www.kimi.com/code/> (membership console
  `https://www.kimi.com/code/console`)
- Documentation: <https://moonshotai.github.io/kimi-code/>,
  <https://www.kimi.com/code/docs/>
- Source/GitHub: <https://github.com/MoonshotAI/kimi-code> (pnpm workspace; the
  CLI is `apps/kimi-code`). MIT, "Copyright (c) 2026 Moonshot AI".
- Version tested: 2.5.3 (`kimi --version`, the numtide/llm-agents.nix pin on
  this host). The newest stable upstream release is 2.6.3 (2026-11-17), the
  version `reprobuild-llm-agent-packages/packages/vendor/kimi-code` packages.
- Short description: **Kimi Code is Moonshot AI's first-party terminal coding
  agent**, binary `kimi`. It is a TypeScript/Node (≥ 22.19) rewrite and
  successor of the Python `kimi-cli` (MoonshotAI/kimi-cli, home `~/.kimi`),
  which it can import with `kimi migrate`. It offers an interactive TUI (the
  default), a one-shot prompt mode (`-p`, text or `stream-json`), an ACP server
  over stdio (`kimi acp`), a local web UI (`kimi web`), and Remote Control
  through Moonshot's relay (`kimi rc`). Its models come from the **Kimi Code
  membership** (Moonshot's coding-plan subscription, `kimi-for-coding`, `k3`,
  …), but it can be pointed at any OpenAI-, OpenAI-Responses-, Anthropic-,
  Google- or Vertex-compatible provider.

### Identifying the first-party agent (what is _not_ it)

- **Kimi API Platform** (`platform.moonshot.ai` / `.cn`) is the pay-as-you-go
  API, not an agent. In Agent Harbor it is the provider `kimi-platform`
  (`moonshot`, models.dev `moonshotai` / `moonshotai-cn`).
- **"Kimi For Coding" / the Kimi Code membership** is the subscription, not an
  agent. It is the provider `kimi` (Account-Onboarding.md OB7). Its key is
  consumed by Kimi Code, and also by Claude Code, OpenCode and other agents
  through its Anthropic- and OpenAI-compatible endpoints.
- **`kimi-cli`** (Python, 2025) is the predecessor. It is retired upstream;
  this campaign does not target it.
- **Kimi chat web app** (`kimi.moonshot.cn`, `docs/KIMI_ADAPTER.md`) is the
  Electron chat-export adapter. It is unrelated and out of scope.

### Vendor / packaging status

- Packaged as a vendor binary in the workspace catalog:
  `reprobuild-llm-agent-packages/packages/vendor/kimi-code/repro.nim` (2.6.3,
  six platform slices, upstream-published sha256, `KIMI_CODE_NO_AUTO_UPDATE=1`
  binding).
- nixpkgs-style build: the numtide/llm-agents.nix `kimi-code` package (2.5.3,
  Node bundle plus wrapper exporting `KIMI_CODE_NO_AUTO_UPDATE=1` and putting
  `rg`/`fd` on `PATH`).
- Not yet in `nix/package-sets/tools.nix`, `nix/agent-versions.nix` or
  `scripts/agent_versions_common.py` (M15). The release channel is GitHub
  Releases with tag `@moonshot-ai/kimi-code@<version>` (and npm
  `@moonshot-ai/kimi-code`). Either `channel: "github"` or
  `channel: "npm", sha_shape: "npm-integrity"` fits the rolling-window
  tooling; npm is preferred because it is a single JS package.
- Source study: the pnpm monorepo is not vendored. M0 research read the
  shipped bundle. M1 clones `MoonshotAI/kimi-code` at the pinned tag into
  `third-party/kimi-code` (workspace `third-party/` convention) for the session
  format and hook code paths.

## Integration Path Decision: native `AgentSoftware` adapter, plus a repaired OpenCode provider mapping

**Decision: (a) a native `AgentSoftware::KimiCode` adapter on the guide's
full-parity path, ACP-first.** Separately, the existing **(b) OpenCode
provider mapping** for the Kimi Code membership is repaired, because it is
broken today. The two paths are complementary, not alternatives:

| Question                   | (a) native `AgentSoftware::KimiCode`                                                         | (b) OpenCode-mediated (`KeyPlan::opencode_member`)     |
| -------------------------- | -------------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| What runs                  | Moonshot's own agent (`kimi`)                                                                | OpenCode, with the membership as its model provider    |
| What it gives the operator | Kimi's own tools, prompts, `AskUserQuestion`, plan mode, swarm subagents, Kimi-tuned harness | The membership's models inside OpenCode's harness      |
| Account consumed           | provider `kimi` (membership key **or** device-code OAuth), optionally any other provider     | provider `kimi` (membership key only), `kimi-platform` |
| Required by DoD parity     | yes — it is a coding-agent binary with ACP, hooks, sessions, a question tool                 | no — it is a provider mapping, not an agent            |
| Current state              | absent                                                                                       | **broken** for the membership (issue below)            |

Why native:

1. **Kimi Code is a coding-agent binary, which is exactly what `AgentSoftware`
   enumerates.** Account-Onboarding.md § "Kimi, Z.ai and MiniMax are providers,
   not agents" is right about the _providers_. It does not cover Moonshot's
   agent. That section is amended (see below) so that the provider `kimi` and
   the agent `kimi-code` are stated separately.
2. **It qualifies for every tier-1 surface.** It has ACP (`kimi acp`,
   `loadSession`, session `fork`/`resume`/`list`), Claude-Code-style hooks for
   Agent Time Travel, a genuine `AskUserQuestion` tool, a plan mode, on-disk
   JSONL sessions, `stream-json` output, MCP, and an arbitrary-base-URL
   provider config for the LLM API proxy. A provider mapping reaches none of
   these.
3. **OpenCode-mediation cannot represent Kimi Code's own auth.** The
   membership's device-code OAuth (`kimi login`, `auth.kimi.*`, rotating
   refresh token) belongs to Kimi Code, not to any models.dev provider.

### The OpenCode `kimi-code` provider-block gap (path b) — refined finding

Issue
[2026-11-22-a-launched-opencode-kimi-code-membership-account-has-no-provider-opencode-can-resolve.org](../../issues/2026-11-22-a-launched-opencode-kimi-code-membership-account-has-no-provider-opencode-can-resolve.org)
(on `origin/issues/credcampaign-20261122`, not yet on `agents`) records that an
OpenCode launch of a membership account writes `{"kimi-code": {…}}` to
`auth.json`. No models.dev provider is named `kimi-code`, and no provider block
is synthesised, so OpenCode answers "Provider not found". The issue and
Account-Onboarding.md both assume that **models.dev does not list the Kimi Code
membership at all.** That assumption is now out of date. A fetch of
`https://models.dev/api.json` on 2026-11-23 shows:

| models.dev id           | name                       | `api`                            | `npm`                       | `env`              | models (abridged)                                                   |
| ----------------------- | -------------------------- | -------------------------------- | --------------------------- | ------------------ | ------------------------------------------------------------------- |
| `kimi-code-plan-global` | Kimi For Coding (kimi.ai)  | `https://api.kimi.ai/coding/v1`  | `@ai-sdk/openai-compatible` | `KIMI_API_KEY`     | `kimi-for-coding`, `kimi-for-coding-highspeed`, `k3`, `k3.1-pro`, … |
| `kimi-code-plan-cn`     | Kimi For Coding (kimi.com) | `https://api.kimi.com/coding/v1` | `@ai-sdk/openai-compatible` | `KIMI_API_KEY`     | same                                                                |
| `moonshotai`            | Moonshot AI                | `https://api.moonshot.ai/v1`     | `@ai-sdk/openai-compatible` | `MOONSHOT_API_KEY` | `kimi-k3`, `kimi-k2.7-code`, …                                      |
| `moonshotai-cn`         | Moonshot AI (China)        | `https://api.moonshot.cn/v1`     | `@ai-sdk/openai-compatible` | `MOONSHOT_API_KEY` | same                                                                |

So the repair is **a mapping fix, not a synthesised provider block**:

- **Launch-time projection.** An OpenCode launch of a `kimi` account writes the
  sealed key into `auth.json` under `kimi-code-plan-global`, or under
  `kimi-code-plan-cn` for a China-region account. It pins the model as
  `<that id>/kimi-for-coding` (add it to `opencode_policy_model_for_provider`),
  and it adds the same id to `provider_env_keys` (`KIMI_API_KEY`). The models.dev
  entry carries the base URL and the npm adapter, so no
  `OPENCODE_CONFIG_CONTENT` provider block is needed. Its endpoint is the
  OpenAI-compatible `/coding/v1` with `Authorization: Bearer`. The same console
  key also authenticates on the Anthropic-compatible `/coding` with
  `x-api-key`, which is what the AH key check uses _(docs; measure in M1 with a
  live key)_.
- **Sealed member id.** It stays `kimi-code` in the vault. That keeps the AL32
  `kimi_code` collector, `account_ref.rs` and every stored account unchanged.
  The rename to a models.dev id happens only at projection time, as a small
  `kimi-code → kimi-code-plan-{global,cn}` table. That table is the single
  place where AH's member ids and models.dev ids differ. The region needs a home
  in the payload, as an optional `region` companion field (`global` default,
  `cn`), mirroring the `china_base_url` the recipe already carries.
- **Fallback.** If the pinned OpenCode's bundled models.dev snapshot predates
  `kimi-code-plan-*` (_measure in M1_ against every pinned OpenCode version),
  the launcher synthesises the equivalent `provider.kimi-code-plan-global`
  block. That block uses `@ai-sdk/openai-compatible` and
  `baseURL https://api.kimi.ai/coding/v1`, and is built the same way as the
  existing `--llm-api` `local` block.

This repair is tracked as milestone **M22** of the campaign. It needs the
Account-Onboarding.md amendment below, so it waits for the same approval.

### Proposed amendment to Account-Onboarding.md (needs human approval)

In § "Kimi, Z.ai and MiniMax are providers, not agents":

1. Replace "for the Kimi Code membership, which models.dev does not list, by
   the member `kimi-code`" with: _the membership is sealed under the member
   `kimi-code` (unchanged, read by the AL32 collector). models.dev lists the
   membership as `kimi-code-plan-global` / `kimi-code-plan-cn`. An OpenCode
   projection writes it under that id, chosen by the account's `region`
   companion, and pins `kimi-for-coding`._
2. Add: _A vendor's **provider** is not an agent. A vendor's first-party
   **coding-agent binary** is (Moonshot's Kimi Code, `AgentSoftware::KimiCode`).
   It consumes the same `kimi` account through its own configuration, as
   Claude Code consumes `claude`._

## Task start-up commands

```bash
# 1. Interactive TUI with an initial prompt? — NOT supported as a positional
#    argument; the TUI starts empty. (measure in M1: whether `-p` with a TTY
#    stays interactive, or AH must type the prompt via the PTY like Goose.)
kimi

# 2. Headless single turn, machine-readable, unattended (AH --non-interactive)
kimi -p "Create hello.py" --output-format stream-json --auto

# 3. ACP server for Agent Harbor (primary integration path)
kimi acp

# Resume / continue / fork
kimi -S <session-id>      # resume that session (no id: interactive picker)
kimi -c                   # continue the newest session for this cwd
kimi fork <session-id>    # fork into a new session
```

- Model: `-m/--model <alias>` names a `[models.<alias>]` entry from
  `config.toml` (default `default_model`). Membership models are aliases
  `kimi-code/<id>`, populated from `GET {base}/models` after login _(source
  L15689)_.
- Permission/approval: `-y/--yolo` ("Ask When Needed"), `--auto` ("Never
  Ask"), default `manual`. Plan mode: `--plan`.
- Agent profiles: `--agent <name>`, `--agent-file <path>`. Extra workspace
  roots: `--add-dir`. Skills: `--skills-dir`.

## Support for custom hooks

Yes, with Claude-Code-shaped hooks in `config.toml`: `[[hooks]]` with `event`,
`matcher`, `command` and `timeout` _(source)_. Events: `PreToolUse`,
`PostToolUse`, `PostToolUseFailure`, `PermissionRequest`, `PermissionResult`,
`UserPromptSubmit`, `Stop`, `StopFailure`, `Interrupt`, `SessionStart`,
`SessionEnd`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`,
`Notification`. A `PostToolUse` hook is the Agent Time Travel step hook, which
fits the Claude pattern in `specs/3rd-Party-Agents/Claude-Code-Hooks.md`. The
hook stdin payload schema and the exit-code semantics (block or continue) are
_measure in M1_.

## Path-triggered instruction rules

`AGENTS.md` loading is hierarchical. From the project root down to the
working directory it reads `.kimi-code/AGENTS.md`, `AGENTS.md` and
`agents.md`. At user level it reads `~/.kimi-code/AGENTS.md` and
`~/.agents/AGENTS.md`, and it warns above 32 KB _(source L77009-77017)_. This
is context loading at session start, not a gate. A real "read X before editing
Y" gate is a `PreToolUse` hook with a `matcher` on `Edit|Write`, which can
block the call. Whether the hook can inject the file text into context is
_measure in M1_.

## Shorthand instructions and slash commands

There are TUI slash commands. Skills are discovered from
`~/.kimi-code/skills`, `~/.agents/skills`, `<proj>/.kimi-code/skills` and
`<proj>/.agents/skills` _(source)_; their invocation semantics follow the
Agent Skills `SKILL.md` convention. Custom slash-command files and argument
substitution are _measure in M1_.

## Modifying the built-in tool list

Built-in tools: `Bash`, `Read`, `Write`, `Edit`, `Glob`, `Grep`, `WebSearch`,
`FetchURL`, `Agent`, `AskUserQuestion` _(source L235452)_. Permission rules are
`allow` / `deny` / `ask` patterns, which gate calls. Custom agent profiles
(`--agent-file`, a Markdown definition) can restrict the tool set per profile.
Whether a profile removes a tool from the request's tool list or only gates it
is _measure in M1_ against a captured request fixture. MCP servers are a
separate list (`mcp.json`).

## How to skip the initial onboarding screens on first launch of the agent?

Minimal synthetic HOME _(source; measure in M1/M2)_:

- `KIMI_CODE_HOME=<synthetic>/.kimi-code` (created 0700).
- `KIMI_CODE_NO_AUTO_UPDATE=1`: no update preflight, background install or
  prompt.
- `KIMI_DISABLE_TELEMETRY=1`.
- `KIMI_CODE_TRUST_WORKSPACE=1`: pre-trusts the workspace. It governs whether
  project `mcp.json` and `local.toml` apply. The exact semantics are _measure in
  M2_.
- A `config.toml` naming one provider and `default_model`, so the TUI does not
  open its login/provider picker. For the proxy (test) path, the env-only
  provider is enough: `KIMI_MODEL_PROVIDER_TYPE=anthropic|openai`,
  `KIMI_MODEL_BASE_URL`, `KIMI_MODEL_API_KEY`, `KIMI_MODEL_NAME`,
  `KIMI_MODEL_MAX_CONTEXT_SIZE`.
- `tui.toml` `[upgrade].auto_install = false` as a second update off-switch.
- `KIMI_CODE_MODEL_CATALOG_REFRESH_ON_START=0`, so a test run does not fetch
  `/models` _(measure in M2)_.

M2 records every first-launch dialog (region choice, login, workspace trust,
"what's new") and the setting that suppresses each.

## Checkpointing (point-in-time restore of chat + filesystem)

No official chat + filesystem checkpoint was found in the 2.5.3 bundle or the
docs. `kimi fork` forks the conversation only. Agent Harbor's time travel
therefore relies on the `PostToolUse` hook plus AH's filesystem snapshots, the
same as for Claude Code. _Measure in M1_ whether the TUI has an undo/rewind
command that also reverts files.

## Session continuation (conversation resume)

`-S [id]`, `-c`, and the hidden `-r/--resume [id]` (the resume hint prints
`kimi -r <id>`). ACP adds `session/load`, plus `sessionCapabilities`
`{list, resume, close, delete, fork, additionalDirectories}`. Only the
conversation is persisted; filesystem state is not. `kimi export [id] -o
x.zip` bundles a session (and the global log). `kimi import-sessions` imports
Claude Code and Codex sessions.

## Where are chat sessions stored?

`$KIMI_CODE_HOME/sessions/<workspaceId>/<sessionId>/` (default
`~/.kimi-code/...` on all OSes, `%USERPROFILE%\.kimi-code` on Windows). Inside:
`wire.jsonl`, whose metadata record carries `protocol_version: "1.5"`, and
`context.jsonl`. The global `$KIMI_CODE_HOME/session_index.jsonl` maps
`{sessionId, sessionDir, workDir}`, and session locks live in `locks/sessions`
_(source)_. How `workspaceId` is derived from the cwd is _measure in M1/M4_.

## What is the format of the persistent chat sessions?

JSONL. `wire.jsonl` is the event log (the wire protocol's records), and
`context.jsonl` is the model context. M4 captures real annotated examples,
identifies the tool-call id field for `EventFusionBuffer` correlation, and
tests surgical trimming (relaunch with `-S` after truncating both files).
`docs/research/Kimi-Code-Session-File-Format.md` is produced in M10.

## Reverse‑engineering policy for session formats

Follow the template policy. Formats are versioned in-file
(`protocol_version`), so the session watcher and writer key their parsers on
that field, and M21 records each pinned version's value.

## How to run the agent with a set of MCP servers?

`$KIMI_CODE_HOME/mcp.json` (user), `<root>/.mcp.json` and
`<cwd>/.kimi-code/mcp.json` (project; these apply only to a trusted workspace)
_(source L61831-61833; docs)_. Transports: stdio, `http`, `sse`. Auth: MCP
OAuth (tokens under `credentials/mcp/`) and `bearerTokenEnvVar`. In ACP mode,
MCP servers arrive in `session/new` (`mcpCapabilities` http + sse). The
`mcp.json` shape follows the Claude Code `mcpServers` convention _(docs;
measure in M1)_.

## Credentials

```yaml
# ah:credentials
kind: rotating-oauth # device-code login; a console API key is static-key
native_paths:
  - '~/.kimi-code/credentials/kimi-code.json' # mainland-cn device login
  - '~/.kimi-code/credentials/kimi-code-env-<sha256[:16]>.json' # other host/base pairs (global, inferred)
  - '~/.kimi-code/config.toml' # [providers.*] api_key / api_key_env
auth_modes: ['oauth_subscription', 'api_key']
rotation: unknown # refresh_token grant with 3 retries; whether it rotates is measure-in-M3
reuse_detection: unknown
headless_token: null # membership console key via config.toml / KIMI_MODEL_API_KEY
token_lifetime: null
subscription_backed: true # both the OAuth login and the console key draw the membership quota
multi_executor: per-executor # until rotation is measured; a console key is shareable
```

- **Device-code OAuth.** `kimi login [--region mainland-cn|global]`, also
  `kimi acp --login`. It calls `POST {oauthHost}/api/oauth/device_authorization`,
  then `/api/oauth/token` (`urn:ietf:params:oauth:grant-type:device_code`), and
  refreshes with `grant_type=refresh_token`. Client id
  `17e5f671-d194-4dfb-9706-5516cb48c098` (both regions). Requests carry the
  `X-Msh-*` device headers _(source L13342-13402, L15198)_. Tokens are saved as
  `{access_token, refresh_token, expires_at, scope, token_type, expires_in}`
  (mode 0600, written atomically). `storage = "keyring"` is also accepted.
  Login writes `[providers."managed:kimi-code"]` (`type="kimi"`, `base_url`,
  `oauth` reference) to `config.toml`.
- **Regions** _(source L16090)_:

  | Region                  | OAuth host              | API base                         |
  | ----------------------- | ----------------------- | -------------------------------- |
  | `mainland-cn` (default) | `https://auth.kimi.com` | `https://api.kimi.com/coding/v1` |
  | `global`                | `https://auth.kimi.ai`  | `https://api.kimi.ai/coding/v1`  |

  The region is persisted in `$KIMI_CODE_HOME/region{,.json}`. Overrides:
  `KIMI_CODE_OAUTH_HOST` (`KIMI_OAUTH_HOST`) and `KIMI_CODE_BASE_URL`.

- **API keys.** Shell variables such as `KIMI_API_KEY` are **not** read
  implicitly. A provider names its key with `api_key` or `api_key_env` in
  `config.toml` _(docs)_. The provider type `kimi` defaults to `KIMI_API_KEY` /
  `KIMI_BASE_URL` (default `https://api.moonshot.ai/v1`) _(source L164689)_,
  which is the pay-as-you-go platform, not the membership.
- **Agent Harbor mapping.** A stored `kimi` account (membership console key)
  projects into a synthetic `config.toml` provider:
  `type="openai"` at `https://api.kimi.ai/coding/v1` (or `.com` for `cn`), or
  `type="anthropic"` at `https://api.kimi.ai/coding`, with `api_key`. Which of
  the two keeps per-model `protocol` behaviour identical to the managed
  provider is _measure in M3_. A device-code login becomes a new onboarding
  method `oauth_device` for provider `kimi`, sealed as Kimi Code's native
  credential file (M18). A `kimi-platform` account projects as `type="kimi"`
  with the platform base.

## Credential switching

**Not measured yet** (M18). Required before merge: a
`scripts/probe_agent_credential_switch.py` profile (native login writer =
`credentials/kimi-code.json` plus the `managed:kimi-code` provider; hosts
`auth.kimi.{com,ai}`, `api.kimi.{com,ai}`; proxy reach through
`KIMI_CODE_BASE_URL`/`KIMI_CODE_OAUTH_HOST` or `HTTPS_PROXY` + Node CA trust),
`kimi-code` in `NIX_AGENTS`, and records for every pinned version. The OAuth
lock (`KIMI_DISABLE_OAUTH_LOCK` exists) suggests cross-process refresh
coordination, which matters for the second-session method.

## API endpoint overrides (LLM API Proxy)

- Test/scenario path: the env-only provider (`KIMI_MODEL_PROVIDER_TYPE`,
  `KIMI_MODEL_BASE_URL`, `KIMI_MODEL_API_KEY`, `KIMI_MODEL_NAME`), or a
  synthetic `config.toml` provider with `base_url`. The proxy can serve
  either the Anthropic Messages or the OpenAI Chat shape. Prefer Anthropic,
  whose tool profile already exists, but `tool_profiles.rs` needs a
  `kimi-code` entry for the Kimi tool names (`Bash`, `Read`, `Write`, `Edit`,
  `Glob`, `Grep`, `FetchURL`, `AskUserQuestion`, `Agent`).
- Production monitoring: transparent MITM of `api.kimi.{com,ai}` (Node TLS →
  `NODE_EXTRA_CA_CERTS`), forwarding `auth.kimi.*` untouched. Side services
  that also need policy: web search/fetch at `{coding base}/search` and
  `/fetch` (overridable with `KIMI_WEB_SEARCH_BASE_URL` and
  `KIMI_WEB_FETCH_BASE_URL`), telemetry `telemetry-logs.kimi.*`, update CDN
  `code.kimi.*`, remote-control relay `code-rc.kimi.*`, and `models.dev` (the
  `kimi provider catalog` only).

## Agent Harbor Output Options Mapping

| AH Options                    | Agent Native Option                    | Notes                                                   |
| ----------------------------- | -------------------------------------- | ------------------------------------------------------- |
| `--output-format=text`        | (default TUI)                          | Full TUI                                                |
| `--output-format=basic-text`  | `-p <prompt>` (`--output-format text`) | Prints the response; single turn                        |
| `--output-format=json`        | ✗ (fallback: `stream-json`, last msg)  | No whole-result JSON mode                               |
| `--output-format=stream-json` | `-p … --output-format stream-json`     | OpenAI-message-shaped JSONL, `meta` and `error` records |
| `--non-interactive`           | `-p` (+ `--auto` for no approvals)     | Exits after the turn                                    |

| Output Format | Output Flavor | Non-Interactive | Supported | Fallback                     |
| ------------- | ------------- | --------------- | --------- | ---------------------------- |
| text          | native        | no              | ✓         | -                            |
| basic-text    | native        | no              | ~         | `-p` is single-turn only     |
| json          | native        | yes             | ~         | last record of `stream-json` |
| stream-json   | native        | yes             | ✓         | -                            |

`stream-json` records _(source L489899)_: `{role:"assistant", content, tool_calls:[{type:"function",…}]}`,
`{role:"tool", tool_call_id, content}`, `{role:"meta", type:"turn.step.retrying"|"system.version"|"session.resume_hint"}`,
`{type:"error", code, message}`.

## Known issues and quirks

- The default region is **mainland-cn** (`kimi.com`). Overseas memberships
  must log in with `--region global`, and an AH-projected home must write the
  region file, or the first request goes to the wrong origin.
- Self-update: the agent rewrites its own install unless
  `KIMI_CODE_NO_AUTO_UPDATE=1`, which every AH launch must set.
- Telemetry is on by default (`KIMI_DISABLE_TELEMETRY=1`).
- Windows needs Git Bash (or `KIMI_SHELL_PATH`).
- The membership model catalog is fetched live (`GET /models`). Offline or
  proxied tests must pin models through the env-only provider or config.
- `kimi rc` / `kimi web` expose the agent over a relay or local HTTP. AH never
  launches them.
- Background tasks and cron (`KIMI_CODE_BACKGROUND_*`, `KIMI_CRON_*`) can
  keep work running after a turn. The sandbox profile must account for
  `KIMI_CODE_BACKGROUND_KEEP_ALIVE_ON_EXIT` _(measure in M1)_.

## Agent-Question Automation & Capability-Model Obligations

Kimi Code joins the authoritative supported set as `AgentSoftware::KimiCode`
(CLI name `kimi-code`, alias `kimi`; direct launcher `ah kimi`). Obligations:

1. **`QuestionAgent::KimiCode`**, wired into `ALL`, `label`, `from_name`,
   `fixture_key` (`kimi-code`) and `software_key` → `AgentSoftware::KimiCode`.
2. **Capability descriptor (2.5.x–2.6.x).** It has a **genuine** question
   tool, `AskUserQuestion`, found in the 2.5.3 bundle's built-in tool registry.
   The kinds, option limits, `max_questions`, and whether it is
   available outside plan mode are _measure in M1_ from a captured `tools.json`.
   They are recorded as TBD until then, never guessed. Answer transport: the
   TUI dialog, and over ACP whatever request the bridge maps it to
   (_measure_). Its consent mechanism is not approval-gate-only, so
   `request_permission_gate: false`. The ACP `session/request_permission`
   approval prompt is modelled separately.
3. **Fixtures.** `agent-requests/kimi-code/<version>/tools.json` (or
   `request.json`), captured through the LLM API proxy for every pinned
   version. `AskUserQuestion` and the other tool names are added to
   `known_tool_names` in `capability_registry_fixtures.rs`.
4. **Native-TUI verdict.** Expected **StructuredChoice**, with a real
   `recognize_kimi_code` over a captured golden screen that adapts to screen
   size. If M12 capture shows the dialog is not a structured choice, the
   verdict falls back honestly to ApprovalPromptOnly.
5. **Golden screen**: `crates/ah-scenario-format/tests/golden-screens/kimi-code-*.txt`,
   referenced in its README.
6. **Modes.** `default` (manual approvals), `yolo` (LaunchFlag `-y`), `auto`
   (LaunchFlag `--auto`) and `plan` (LaunchFlag `--plan`). In-session entry by
   slash command or key chord, and ACP `session/set_mode`, are _measure in M1_.
   An unmeasured entry is `EntryUnknown`, not omitted.
7. **E2E**: a `matrix_native_tui.rs` verdict plus a
   `tests/scenarios/e2e/kimi-code-native-tui-question.yaml` scenario, answered
   by both the human path and the Manager path. A missing binary is a tracked
   skip.
8. **Upkeep**: covered by the CM3 workflow once the rolling window (M21) pins
   it. Every TBD above stays explicit.

## References

- Bundle: `@moonshot-ai/kimi-code@2.5.3` `dist/main.mjs` (local Nix store path
  `kimi-code-2.5.3`).
- Packaging: `reprobuild-llm-agent-packages/packages/vendor/kimi-code/repro.nim`,
  `inventory/upstream.toml`.
- <https://moonshotai.github.io/kimi-code/>,
  <https://www.kimi.com/code/docs/en/kimi-code/models.html>,
  <https://www.kimi.com/code/docs/en/kimi-code/membership.html>
- <https://models.dev/api.json> (fetched 2026-11-23; `kimi-code-plan-global`,
  `kimi-code-plan-cn`, `moonshotai`, `moonshotai-cn`)
- [Account-Onboarding.md](../Account-Onboarding.md) OB7, AL32;
  [Subscription-Model.md](../Subscription-Model.md) § Moonshot;
  `crates/ah-credentials/src/onboarding.rs` (`KeyPlan::opencode_member`);
  `crates/ah-agents/src/opencode.rs`; `crates/ah-agents/src/native_model_policy.rs`.
