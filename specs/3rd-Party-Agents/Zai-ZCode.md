# Z.ai ZCode — Integration Notes

> **Status: DRAFT — awaiting human approval (Phase 1, M0).** Nothing in this
> document is implemented. Facts marked _(source)_ were read from the upstream
> repository at tag `v4.0.0` (commit `a4b4445141eb`, 2026-11-23); facts marked
> _(measure in M1)_ are research claims that the PoC must confirm before any
> code depends on them. Campaign tracker:
> [2026-11-23-Zai-ZCode-Integration.milestones.org](../../milestones/2026-11-23-Zai-ZCode-Integration.milestones.org).

## Overview

- Website: <https://z.ai> (product origin `https://zcode.z.ai`)
- Documentation: the repository's CLI handbook,
  `apps/zcode-cli/docs/usage/01-quickstart.md` … `13-automation.md` (Chinese);
  Z.ai's developer docs at <https://docs.z.ai/devpack/> cover only the GLM
  Coding Plan as used from _other_ agents.
- Source/GitHub: <https://github.com/zai-org/ZCode> — Apache-2.0, published
  2026-09-20; tags `v3.14.x` … `v3.18.2`, `v4.0.0` (2026-11-23).
- Version tested: none yet (research read `v4.0.0`; the standalone CLI package
  `@zcode/cli` reports its own `0.1.0`/`0.16.x` numbering, which the handbook
  warns is not a capability contract — the product tag is what we pin).
- Short description: **ZCode is Z.ai's (Zhipu's) first-party coding agent.** It
  ships as an Electron "Agentic Development Environment" (desktop app) and,
  from the same TypeScript/Node monorepo, a standalone CLI `zcode`: no
  arguments opens a TUI, `--web` serves the agent as a local web app, any other
  arguments drive the headless agent CLI. Default models are Z.ai's GLM family
  (GLM-5.3, GLM-5.3-Flash, GLM-5-Turbo, reasoning `low|high|max`); it can also
  be pointed at any OpenAI-Chat, OpenAI-Responses or Anthropic-Messages
  provider.

### Identifying the first-party agent (what is _not_ it)

| Name                                                | What it is                                                                                              | In scope?                                                         |
| --------------------------------------------------- | ------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| **ZCode** (`zai-org/ZCode`, binary `zcode`)         | Z.ai's own agent harness — desktop + CLI/TUI                                                            | **Yes**                                                           |
| `zcode-app-cli` (npm)                               | Community package that wraps the agent out of a desktop release; also installs a `zcode` command        | No — not Z.ai's; name collision to guard against in health probes |
| `@z_ai/coding-helper` (`coding-helper` / `chelper`) | Z.ai's configurator that writes GLM Coding Plan settings into _other_ agents (Claude Code, OpenCode, …) | No — not an agent                                                 |
| CodeGeeX                                            | Zhipu's older IDE-extension assistant                                                                   | No — editor extension, not a CLI agent                            |
| `glm-acp-agent` (community)                         | Third-party ACP agent over the Coding Plan                                                              | No                                                                |

### Vendor / packaging status

There is **no npm package, Homebrew formula or hosted CLI installer**; the
website offers only the desktop download. The CLI is built from source:
Node.js `24.14.0` and pnpm `10.33.2` (`mise.toml`), `pnpm bootstrap`,
`pnpm build:zcode --base-url <url>`, producing
`dist/zcode/releases/<version>/zcode-<version>.tar.gz` plus an `install.sh`
that installs into `~/.zcode/runtime` and links `~/.local/bin/zcode`
(`ZCODE_DIST_HOME`, `ZCODE_DIST_BIN_DIR`) _(source: README.en.md)_. The
artifact is a Node SEA/bundle (`apps/zcode-cli/packages/cli/dist/zcode.cjs`),
not a native binary. Packaging therefore means a `vendor/zcode` submodule and a
Nix derivation that runs the pnpm build offline (M0/M15) — materially more work
than the npm-published agents.

## Integration Path Decision: native `AgentSoftware` adapter (plus the existing OpenCode provider mapping, repaired)

**Decision: (a) a native adapter — `AgentSoftware::Zcode`, direct launcher
`ah zcode`, Native-TUI path (no ACP).** The OpenCode-mediated mapping
(`KeyPlan::Zai` → `zai-coding-plan`) is kept as a _separate, complementary_
surface ("run OpenCode on GLM"), not as the Zai agent integration, and it has
gaps of its own that this campaign records (§"OpenCode provider-mapping path").

Rationale:

1. **ZCode is a full agent harness, not a model endpoint.** It has its own TUI,
   headless JSON/NDJSON modes, session store and resume, permission modes
   including a plan mode, Claude-style hooks (`PreToolUse`, `PostToolUse`, …),
   MCP, skills, plugins, subagents, `AGENTS.md`, and a genuine
   `AskUserQuestion` tool. None of that is reachable through OpenCode, which
   would only be borrowing GLM as a model. The DoD (tier-1 parity) is defined
   over exactly these agent surfaces.
2. **Its subscription entitlement is reachable only through ZCode.** ZCode
   signs in with a Z.ai (or BigModel) account over OAuth and then mints
   short-lived _project access tokens_ for the Coding Plan from that login
   (`adapters/src/auth/coding-plan-api-key.ts`) — membership-backed
   credentials with no OpenCode equivalent. OpenCode can only consume a
   static Coding Plan API key.
3. **No ACP.** ACP existed and was removed: the CLI's unit suite asserts
   `rejects the removed acp command` → `Unknown command: acp`
   _(source: apps/zcode-cli/packages/cli/tests/cli.unit.test.ts:6191)_. The
   `app-server` subcommand serves ZCode's own RPC protocol
   (`packages/rpc`, `bootstrap/src/zcode-protocol/`), not ACP. So M7 (ACP test
   infrastructure) is **skipped** and M9 (output matcher) is **required**.
   `AgentSoftware::Zcode.supports_acp()` is `false`.
4. **Hybrid credential reuse is cheap.** A `KeyPlan::Zai` key that onboarding
   already seals for OpenCode can also be projected into ZCode's
   `provider_config.json` as an `api-key` provider (below), so one sealed key
   serves both agents; the OAuth membership is ZCode-only.

Naming: variant `AgentSoftware::Zcode`, CLI string `zcode` (aliases accepted
by `from_str_flexible`: `z-code`, `zai-zcode`), display name "ZCode (Z.ai)",
Cargo feature `zcode`. `zai`/`glm` are **not** aliases — they name the
provider/plan, which OpenCode also serves.

### Task start-up commands

_(source: apps/zcode-cli/docs/usage/02-cli-reference.md, 06-sessions.md)_

- Direct prompt: `zcode --prompt "<text>"` / `-p` (non-empty). `--cwd <abs>`
  sets the working directory.
- Interactive vs non-interactive: no arguments → TUI; `--prompt` → headless,
  one turn, exits. An initial prompt _into the TUI_ is not documented
  _(measure in M1 — if absent, the adapter types the prompt after launch)_.
- Output: `--json`, or `--output-format text|json|stream-json` (overrides
  `--json`); `stream-json` is NDJSON ending in a `type:"result"` line. The JSON
  result carries `sessionId`, `traceId`, `response`, `eventCount`, `projection`,
  `usage`.
- Resume: `--resume <sessionId>` or `--continue`/`-c` (latest in cwd); mutually
  exclusive.
- Model: **no `--model` flag** (the handbook explicitly lists `--print`,
  `--model`, `--settings`, `--max-turns`, `--allowed-tools`, `--permission-mode`
  as _not_ supported). The model is chosen by
  `~/.zcode/v2/provider_config.json` → `defaultModelSelection`, so AH's
  `--zcode-model`/`--model` must be realized by writing that file in the
  synthetic HOME.
- Modes: `--mode plan|build|edit|yolo|guarded` (`--prompt` defaults to `yolo`;
  `guarded` absent on older builds); `--target <objective>` /
  `--target-replace` (goal mode, exclusive with `--prompt`);
  `--workflow-mode disabled|onDemand|alwaysOn`.
- Other: `--disallowed-tools "<names>"` (removes tools at registration),
  `--attach`, `--agent-always-background on|off`, `--browser-use=headless`,
  `--locale`, `--no-color`, `--version`/`-v`; subcommands `login [zai|bigmodel]
[--no-browser]`, `logout`, `doctor --json`, `skills|commands|plugins list`,
  `hooks trust status`, `app-server`.

```sh
# 1. Interactive TUI in a workspace
zcode
# 2. Headless single turn, machine-readable, unattended (AH --non-interactive)
zcode --prompt "Fix the failing test" --cwd "$PWD" --mode yolo --output-format stream-json --no-color
# 3. Resume a recorded session headlessly
zcode --prompt "continue" --resume sess_abc123 --cwd "$PWD" --mode yolo --json
```

### Support for custom hooks

Yes — Claude-Code-shaped _(source: 09-hooks.md)_. Events: `SessionStart`,
`UserPromptSubmit`, `PreToolUse`, `PermissionRequest`, `PostToolUse`,
`PostToolUseFailure`, `Stop`. Configured in the runtime config
(`~/.zcode/cli/config.json` or project `zcode.json` / `.zcode/config.json`)
under `hooks.enabled` + `hooks.events.<Event>[] = {matcher, hooks:[{type:
"process", command, args, timeoutMs}]}`; stdin is JSON with
`hook_event_name`, stdout may return `hookSpecificOutput.permissionDecision`.
Exactly one of `PostToolUse`/`PostToolUseFailure` runs per tool call — a
per-step hook suitable for Agent Time Travel snapshots. **Project hooks need
separate workspace trust** (`zcode hooks trust …`); AH must install its hooks
at **user** scope in the synthetic HOME, which needs no trust _(measure in M1)_.

### Path-triggered instruction rules

No path-triggered rule mechanism is documented. `AGENTS.md` (user
`~/.zcode/AGENTS.md` then project) is always-on context; skills are
model-invoked. A `PreToolUse` hook matching `Read|Edit|Write` can _gate_ a
call (deny with a reason telling the agent to read file X first) — that is a
real gate, unlike a prompt note _(measure in M1: exact tool names)_.

### Shorthand instructions and slash commands

TUI slash commands (`/help`, `/login`, `/logout`, `/goal …`) plus custom
commands and skills (`08-skills.md`, `zcode commands list`). Headless dispatch
differs from the TUI: slash commands placed in `--prompt` are not all executed
_(source: 06-sessions.md)_. Argument substitution semantics: _(measure in M1)_.

### Modifying the built-in tool list

`--disallowed-tools "A B C"` removes whole tools at registration;
`permission.disallowedTools` in config is a permission rule (gates a call, does
not remove the tool, and is not guaranteed to bind `yolo`). MCP tools are a
separate registry (`mcp__` prefix), disabled wholesale by `features.mcp:false`.
Feature flags: `features.{mcp,subagent,memory,skill}`, `plugins.enabled`,
`skills.enabled`, `hooks.enabled` _(source: 03-config.md, 04-tools.md)_.

### How to skip the initial onboarding screens on first launch of the agent?

Headless `--prompt` has no onboarding UI; it needs only a resolvable provider.
For a synthetic HOME _(measure in M1/M2)_:

- `HOME=$SYNTH USERPROFILE=$SYNTH ZCODE_DATA_BASE_DIR=$SYNTH` — the handbook's
  own isolation recipe (13-automation.md:34); `ZCODE_STORAGE_DIR` alone is
  insufficient.
- Write `$SYNTH/.zcode/v2/provider_config.json` (schemaVersion 1) with one
  `api-key` provider and `defaultModelSelection` — no login needed.
- Write `$SYNTH/.zcode/cli/config.json` with the features AH wants and `ui.locale`.
- Make sure no stray `.env` exists up the tree from the cwd (the CLI loads
  `.env` files walking upward without overriding existing vars).
- For OAuth projection, set `ZCODE_CREDENTIAL_SECRET` (see Credentials) so a
  headless host without Secret Service can decrypt `credentials.json`.
- TUI first-run screens (locale, login, trust): enumerate in M2.

### Checkpointing (point-in-time restore of chat + filesystem)

The desktop app has "file rewind" (v3.2.2 changelog, via a secondary source).
The CLI documents **no** checkpoint/restore: `--resume` restores conversation
only, never files _(source: 06-sessions.md)_. AH's own snapshots (hooks above)
provide the filesystem side. Whether the CLI TUI exposes rewind: _(measure in M1)_.

### Session continuation (conversation resume)

`--resume <id>` / `--continue`; same data dir and cwd required; resume does
not roll back the workspace, plugins or external state; `traceId`/`turnId` may
change across processes.

### Where are chat sessions stored?

**SQLite**, not JSONL: `~/.zcode/cli/db/db.sqlite` by default
(`ZCODE_SESSION_DB_PATH`, `ZCODE_STORAGE_DIR` relocate it) on all OSes, under
`$ZCODE_DATA_BASE_DIR/.zcode/` when set. Logs: `ZCODE_LOG_DIR`. The schema is
declared an implementation detail; WAL mode implies readers must use a
read-only connection and copies need the SQLite backup API.

### What is the format of the persistent chat sessions?

Undocumented SQLite schema; upstream also ships a trajectory converter
(`pnpm --filter @zcode/prompt-trajectory model-io`, over a
`model-io-session.jsonl`) _(source: 13-automation.md)_. M4 must reverse-engineer
the tables from a recorded session per the policy below and decide whether the
watcher polls SQLite (read-only, WAL-aware) or consumes `stream-json`. Trimming
(forking) means writing rows into a copy of the database — feasible but
version-fragile; record per-version notes.

### Reverse‑engineering policy for session formats

As in the template: record a minimal session with a pinned version, dump the
schema (`sqlite3 -readonly db.sqlite .schema`), identify session/turn/message/
tool tables and ID derivation, trim on a backup and relaunch with `--resume`.

### How to run the agent with a set of MCP servers?

Runtime config `mcp.servers.<name>` with `type: "stdio"` (`command`, `args`,
`enabled`, `timeoutMs`), `type: "http"` (`url`, `headers`, `oauth`) or legacy
`type: "sse"`; requires `features.mcp: true`; user config wins over project
for the same name; `protocolVersion: auto|legacy|2026-07-28`
_(source: 07-mcp.md)_. There is no `--mcp-config` flag, so AH writes the
servers into `$SYNTH/.zcode/cli/config.json`.

```json
{
  "features": { "mcp": true },
  "mcp": {
    "servers": {
      "ah": { "type": "stdio", "command": "ah", "args": ["mcp", "serve"], "enabled": true },
      "remote": { "type": "http", "url": "https://example.invalid/mcp" }
    }
  }
}
```

### Credentials

_(source: apps/zcode-cli/packages/adapters/src/auth/, packages/shared/src/credential-security/, packages/services/src/oauth/)_

Two independent credential kinds:

1. **Account login (OAuth membership)** — `zcode login [zai|bigmodel]
[--no-browser]` (also `/login`). Z.ai: authorize at
   `https://chat.z.ai/api/oauth/authorize`, token at
   `https://zcode.z.ai/api/v1/oauth/token`, then a business login at
   `https://api.z.ai/api/auth/z/login`; the CLI uses a localhost callback.
   Stored in **`~/.zcode/v2/credentials.json`** (or `ZCODE_CREDENTIALS_FILE`,
   or under `ZCODE_DATA_BASE_DIR`) as keys `oauth:active_provider`,
   `oauth:zai:{access_token,refresh_token,user_info}`,
   `oauth:zai_cn:*`, `oauth:bigmodel:*`, `zcodejwttoken`. **Values are
   encrypted** (AES-256-GCM) with a key from the OS credential store; headless
   hosts need Secret Service or `ZCODE_CREDENTIAL_SECRET` /
   `ZCODE_CREDENTIAL_SECRET_FILE` (32–4096 bytes, mode 0600). From the login it
   mints short-lived Coding Plan _project access tokens_ on demand.
2. **API key (static)** — plaintext `apiKey` in
   `~/.zcode/v2/provider_config.json` (`access.type: "api-key"`), no `${ENV}`
   substitution. Legacy `ZCODE_API_KEY`/`ZCODE_MODEL` are not honoured by the
   new format. Z.ai Coding Plan key endpoints: OpenAI-chat
   `https://api.z.ai/api/coding/paas/v4`, Anthropic `https://api.z.ai/api/anthropic`;
   China: `https://open.bigmodel.cn/api/coding/paas/v4`,
   `https://open.bigmodel.cn/api/anthropic`. The membership path instead uses
   ZCode's own plan gateway `https://zcode.z.ai/api/v1/zcode-plan`
   (`/anthropic` for Messages). Which wire the built-in Z.ai provider uses
   by default: _(measure in M1; the BigModel Coding Plan default was moved
   back to Anthropic Messages per legacyZCodeConfigProviderReader.ts:447)_.

```yaml
# ah:credentials
kind: rotating-oauth # membership login; a static-key mode also exists
native_paths: ['~/.zcode/v2/credentials.json', '~/.zcode/v2/provider_config.json']
auth_modes: ['oauth_subscription', 'api_key']
rotation: unknown # measure: does refresh rotate the refresh token?
reuse_detection: unknown
headless_token: null # no env-var token; ZCODE_CREDENTIAL_SECRET only unlocks the file
token_lifetime: null
subscription_backed: true # OAuth login draws the GLM Coding Plan / ZCode plan entitlement
multi_executor: unknown # measure: concurrent use of one login on two hosts
```

AH-managed home projection: an API-key account → write
`provider_config.json` (0600). An OAuth account → AH seals the _decrypted_
values and re-encrypts them into the synthetic `credentials.json` under an
AH-chosen `ZCODE_CREDENTIAL_SECRET_FILE`, so the host keyring is never touched
_(feasibility to confirm in M3; depends on the cipher's on-disk format)_.

### Credential switching

**Not yet measured** — required before M18 closes. Plan: run
`scripts/probe_agent_credential_switch.py` for every pinned ZCode version
against both native files. Expected levers, to measure rather than assume:
`ZCODE_HTTP_PROXY` + `ZCODE_AGENT_CA_CERT` reach the probe (the CLI ignores
generic proxy variables, so `HTTPS_PROXY` alone is not enough);
`provider_config.json` rewrite (is it re-read per turn or cached per
process?); `credentials.json` rewrite (cross-process file lock
`<file>.keyring` and the `oauth:session_revision` key suggest live re-read);
`/login` inside the TUI. Record per-range results and the
[Credential-Switching.md § Decision rules](Credential-Switching.md#decision-rules)
strategy here.

### OpenCode provider-mapping path (existing; complementary)

Onboarding seals a `KeyPlan::Zai` key under the OpenCode `auth.json` member
`zai-coding-plan` (`crates/ah-credentials/src/onboarding.rs`,
`KeyPlan::opencode_member`). That id **is** a models.dev provider
(`env: ZHIPU_API_KEY`, `npm: @ai-sdk/openai-compatible`,
`api: https://api.z.ai/api/coding/paas/v4`, models `glm-4.7 … glm-5.4`,
models.dev 2026-11-23), so — unlike `kimi-code`
(issue `2026-11-22-a-launched-opencode-kimi-code-membership-account-has-no-provider-opencode-can-resolve`)
— OpenCode can resolve it. Remaining gaps, tracked as M22 of the campaign:

- `crates/ah-agents/src/opencode.rs` `provider_env_keys` has no
  `zai-coding-plan`/`zai` → `ZHIPU_API_KEY` row, so the no-credential warning
  misses an env-provided Z.ai key.
- `native_model_policy::opencode_policy_model_for_provider` pins no model for
  `zai-coding-plan`, so an account launch relies on OpenCode's default model.
- The mainland-China plan (`zhipuai-coding-plan`, `open.bigmodel.cn`) has no
  `KeyPlan`.

### Agent Harbor Output Options Mapping

| AH Options                    | Agent Native Option                          | Notes                         |
| ----------------------------- | -------------------------------------------- | ----------------------------- |
| `--output-format=text`        | (no args → TUI)                              | Full TUI                      |
| `--output-format=basic-text`  | `--prompt … --output-format text --no-color` | headless; one turn only       |
| `--output-format=json`        | `--prompt … --output-format json`            | result object at completion   |
| `--output-format=stream-json` | `--prompt … --output-format stream-json`     | NDJSON, final `type:"result"` |
| `--non-interactive`           | `--prompt …` (+ `--mode yolo` explicit)      | exits after one turn          |

| Output Format | Output Flavor | Non-Interactive | Supported                   | Fallback            |
| ------------- | ------------- | --------------- | --------------------------- | ------------------- |
| text          | native        | no              | ✓ (expected)                | -                   |
| basic-text    | native        | no              | ✗ — headless is single-turn | `--non-interactive` |
| json          | native        | yes             | ✓ (expected)                | -                   |
| stream-json   | native        | yes             | ✓ (expected)                | -                   |

All four rows: _(measure in M1)_.

### Known issues and quirks

- Build-from-source only; Node 24 + pnpm; the `zcode` command name collides
  with the community `zcode-app-cli` — the health probe must check provenance.
- No `--model` flag; model is file-configured.
- `yolo` still refuses tools with `alwaysAsk`, untrusted project hooks or a
  hook block; a refused tool can still end with exit code `0` — AH must judge
  success from events, not the exit status.
- In headless `--prompt` there is no approval client: tools needing approval
  fail (`ZCode requested permissions to use <Tool>, but you haven't granted it
yet.`; in `guarded`: `No permission client configured`). `AskUserQuestion`,
  `EnterPlanMode`, `ExitPlanMode` must be disallowed or answered by AH.
- Telemetry/product traffic to `zcode.z.ai`, `cdn-zcode.z.ai`, `chat.z.ai`
  besides the model API — the MITM route list must cover them (M17).
- The handbook is in Chinese; versions move fast (four tags in November 2026).

### Agent-Question Automation & Capability-Model Obligations

Status per obligation (all _planned_, gated on spec approval):

1. **`QuestionAgent::Zcode`** in
   `crates/ah-scenario-format/src/agent_question/capabilities.rs`, wired into
   `ALL`, `label`, `from_name`, `fixture_key` (`zcode`), `software_key` →
   `AgentSoftware::Zcode` (requires the variant first, M5).
2. **Capability descriptor.** Research evidence of a _genuine_ structured
   question tool: `AskUserQuestion` is a registered ZCode tool, alongside
   `EnterPlanMode`/`ExitPlanMode` (the handbook's unattended template disallows
   all three — 04-tools.md:21). The descriptor's question kinds,
   `max_questions`, option/header limits and whether it is plan-mode-only stay
   **TBD until fixtures are captured**; do not claim them from the docs. The
   answer transport in the TUI is the on-screen picker; over headless
   `--prompt` there is no answering client (the tool fails) — so
   `surfaced_over` is `native_tui` only unless `app-server` proves otherwise.
3. **Fixtures** `agent-requests/zcode/<version>/tools.json` (or
   `request.json`) captured from a real run against the LLM API proxy, for
   each pinned version. No hand-written tool declarations.
4. **Native-TUI recognizer verdict: expected `StructuredChoice`**
   (`recognize_zcode`, screen-size-adaptive) — provisional until a golden
   screen shows the picker; fall back to `ApprovalPromptOnly` only if the TUI
   turns out to render the question as free text.
5. **Golden screen** under `crates/ah-scenario-format/tests/golden-screens/`
   captured from the real TUI.
6. **Mode entry.** Plan mode: `cli_flag` `--mode plan` at launch; in-session
   entry via the `EnterPlanMode` tool / TUI key chord _(measure)_; goal mode:
   `cli_flag` `--target` and `slash_command` `/goal`. Record each per version
   in the mode table; no substitution between mechanisms.
7. **`matrix_native_tui.rs`** entry: real `zcode` asks a genuine
   `AskUserQuestion`, parked by the M12 pipe, answered by both human and
   Manager paths; tracked skip (`ci_skip_tracker`) when the binary is absent.
8. **Upkeep (CM3)**: register `zcode` with version detection off the git
   tags; keep the TBD markings above until fixtures resolve them.

## References

- Upstream repo and handbook: <https://github.com/zai-org/ZCode>,
  `apps/zcode-cli/docs/usage/*.md`, `README.en.md` (tag `v4.0.0`).
- Removed ACP: `apps/zcode-cli/packages/cli/tests/cli.unit.test.ts:6191`.
- OAuth/credentials: `packages/services/src/oauth/providers/zaiProviderConfig.ts`,
  `apps/zcode-cli/packages/adapters/src/auth/shared-credentials.ts`,
  `packages/shared/src/credential-security/systemCredentialCipher.ts`.
- Endpoints: `packages/shared/src/zcodeEndpoint.ts`,
  `packages/services/src/model-provider/legacyZCodeConfigProviderReader.ts`.
- models.dev providers `zai`, `zai-coding-plan`, `zhipuai`, `zhipuai-coding-plan`:
  <https://models.dev/api.json>.
- Z.ai Coding Plan tool docs: <https://docs.z.ai/devpack/tool/coding-tool-helper>,
  <https://docs.z.ai/scenario-example/develop-tools/opencode>.
- Secondary reviews (used only where the repo was silent, and flagged):
  <https://flaviocopes.com/zcode/>,
  <https://www.digitalapplied.com/blog/zcode-glm-5-2-agentic-development-environment-guide>,
  <https://flowtivity.ai/blog/zcode-glm-coding-agent-harness/>.
