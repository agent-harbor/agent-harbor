# Z.ai ZCode — Integration Notes

> **Status: APPROVED (2026-11-23, operator; milestone review waived for the
> native-adapter path).** Implementation is in progress (M5: the
> `AgentSoftware::Zcode` adapter). Facts marked _(source)_ were read from the
> upstream repository at tag `v4.0.0` (commit `a4b4445141eb`, 2026-11-23);
> facts marked _(measured)_ come from the PoC in § Measured behaviour; facts
> still marked _(measure in M1)_ are research claims that must be confirmed
> before any code depends on them. Campaign tracker:
> [2026-11-23-Zai-ZCode-Integration.milestones.org](../../milestones/2026-11-23-Zai-ZCode-Integration.milestones.org).

## Overview

- Website: <https://z.ai> (product origin `https://zcode.z.ai`)
- Documentation: the repository's CLI handbook,
  `apps/zcode-cli/docs/usage/01-quickstart.md` … `13-automation.md` (Chinese);
  Z.ai's developer docs at <https://docs.z.ai/devpack/> cover only the GLM
  Coding Plan as used from _other_ agents.
- Source/GitHub: <https://github.com/zai-org/ZCode> — Apache-2.0, published
  2026-09-20; tags `v3.14.x` … `v3.18.2`, `v4.0.0` (2026-11-23).
- Version tested: tag `v4.0.0`, whose CLI bundle prints **`0.18.0`** for
  `zcode --version` _(measured)_: the standalone CLI reports its own version
  line, not the product tag, and the handbook warns that it is not a
  capability contract. Pinning therefore maps CLI versions to tags
  (`0.18.0` ↔ `v4.0.0`).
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

The desktop app's own launcher is also named `zcode` (the Nix `zcode` package,
desktop `3.17.2` on the fleet hosts in November 2026, is an Electron wrapper),
and its `--version` starts Electron, which exits with a Zygote failure on a
host with no display. A `zcode` found on `PATH` is therefore not assumed to be
the CLI. **Provenance comes from where the binary came from, never from what it
prints.** (_Amended 2026-12-02, ☐ proposed._) The `zcode` Agent Harbor's own derivation builds from a pinned tag
(M15), or the one `AH_ZCODE_BINARY` names, is the ZCode CLI by provenance. A
`zcode` found only on `PATH` is a candidate: it is used only when it answers
with a ZCode CLI version line (any other program can print one, so this
identifies the version, not the program), and the health probe reports it as
`provenance: unverified`, which an approval or a credential-bearing launch
policy can refuse. The real-binary adapter test skips (tracked) when a
PATH-found `zcode` does not answer with a ZCode CLI version line, and fails
only when `AH_ZCODE_BINARY` pins a binary that does not.

> **Never probe ZCode with `zcode --help`.** On 2026-12-04 the
> configuration survey ran `zcode --help` against ZCode 3.17.2: it printed no
> help, opened the ZCode Electron desktop app, logged the macOS Finder service
> `~/Library/Services/Open in ZCode.workflow` as installed and wrote
> crash-reporter directories under `~/.zcode/v2/crash`
> ([survey](../../docs/research/Agent-Configuration-Survey-2026-12/Antigravity-Grok-Muse-ZCode-MiniMax-Kimi.md)).
> The desktop launcher accepts no CLI flags, so any argument starts the GUI.
> Agent Harbor's ZCode version probe never executes the `zcode` binary with
> `--help`: it passes only `--version`, and only after inspecting the resolved
> executable without running it. An executable inside a macOS `.app` bundle,
> one with an Electron `resources/app.asar` (or `../Resources/app.asar`)
> beside it, or a wrapper script that `exec`s such a program is refused as
> the desktop app, with an error naming the evidence and `AH_ZCODE_BINARY`.
> The same inspection guards every other place that runs a `zcode` it did not
> build: the generic `installed_version::version_of` and the recovery
> registry's declared probe (`recovery_probe`, which also refuses any declared
> arguments other than `--version`), the session writer's schema-template run
> (`zcode_session::schema_template_from_binary`, `zcode --resume <absent id>`),
> the launcher e2e test's CLI discovery (`launcher_recording.rs`) and the
> native-TUI harness's version probe (`version_matrix::probe_launch_version`).
> See `crates/ah-agents/src/zcode.rs` (`detect_version`),
> `crates/ah-agents/src/zcode_probe.rs` and the test
> `sac_m0_zcode_probe_never_opens_gui`. Tests and agents follow the same rule:
> nothing runs `zcode --help` or another argument that reaches the desktop
> launcher. A _launch_ (`prepare_launch`) does not inspect the binary yet: a
> `zcode` on `PATH` that is the desktop app is refused at the version probe,
> and a launch that skips the probe would still reach it.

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
  one turn, exits. The TUI accepts **no initial prompt** _(source: run.ts —
  positionals are subcommands)_. The adapter refuses an interactive launch
  that carries a prompt: typing one into the ready TUI needs a recorder-side
  prompt injector that no adapter has yet, which the output matcher (M9) does
  not provide by itself.
- Output: `--json`, or `--output-format text|json|stream-json` (overrides
  `--json`); `stream-json` is NDJSON ending in a `type:"result"` line on
  success and at `turn.failed` on failure. The JSON result carries
  `sessionId`, `traceId`, `response`, `eventCount`, `projection` and `usage`
  _(measured; § Measured behaviour)_.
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
Process hooks take `command` + `args`; a plain `command` hook type exists
too, and exit status 2 blocks. Project hooks are trusted per digest with
`zcode hooks trust grant` (<https://github.com/zai-org/ZCode/tree/main/apps/zcode-cli/docs/usage>,
checked 2026-12-04). Exactly one of `PostToolUse`/`PostToolUseFailure` runs per tool call — a
per-step hook suitable for Agent Time Travel snapshots. **Project hooks need
separate workspace trust** (`zcode hooks trust …`); AH must install its hooks
at **user** scope in the synthetic HOME, which needs no trust _(measure in M1)_.
The adapter does so (M10): the snapshot command on `PostToolUse` and
`PostToolUseFailure` (matcher `Bash|Write|Edit`, an exact-name list), and the
activity command on `Stop` and `UserPromptSubmit`. They are appended after the
home's own hooks, and `hooks.enabled` is set. ZCode has no `SubagentStop`, so
sub-agent boundaries are not reported. ZCode has no per-process settings
flag, so a launch in the caller's own home installs no hook and warns; a hook
there would fire in every later ZCode session on the host.

### Path-triggered instruction rules

No path-triggered rule mechanism is documented. `AGENTS.md` (user
`~/.zcode/AGENTS.md` then project) is always-on context; skills are
model-invoked. A `PreToolUse` hook matching `Read|Edit|Write` can _gate_ a
call (deny with a reason telling the agent to read file X first) — that is a
real gate, unlike a prompt note. The file tools are named `Read`, `Edit` and
`Write` (measured, 0.18.0; § Measured behaviour).

### Shorthand instructions and slash commands

TUI slash commands (`/help`, `/login`, `/logout`, `/goal …`) plus custom
commands and skills (`08-skills.md`, `zcode commands list`). Headless dispatch
differs from the TUI: slash commands placed in `--prompt` are not all executed
_(source: 06-sessions.md)_. Argument substitution semantics: _(measure in M1)_.

### Skills, instructions and permission modes

Source: <https://github.com/zai-org/ZCode/tree/main/apps/zcode-cli/docs/usage>
(`03-config.md`, `08-skills.md`), checked 2026-12-04.

- **Skills:** user and project `.zcode/skills` and `.agents/skills` (`.zcode`
  wins), `skills.roots`, plugins; standard `SKILL.md` fields; gated by
  `features.skill` and `skills.enabled`.
- **Commands:** plugin `commands/<name>.md` with frontmatter `description` and
  `argument-hint`; the body uses `$ARGUMENTS`. `zcode commands list --json`
  lists them; a headless `--prompt "/hello x"` expands one.
- **Instructions:** `~/.zcode/AGENTS.md`, then the project `AGENTS.md`. Other
  products' instruction files (`CLAUDE.md` and the like) are not read, and
  there is no rules directory.
- **Subagents:** `features.subagent` and `--workflow-mode`; custom agent files
  are not documented.
- **Permission modes:** `--mode plan|build|edit|yolo|guarded` (`--prompt`
  defaults to `yolo`); `permission.disallowedTools`, allow rules, `alwaysAsk`.
- **Ignore files:** none documented.

**Agent Harbor's Extensions facets** for ZCode: skills, MCP servers and
plugins are all **unverified**. MCP stays unverified even though the launcher
writes servers into `<home>/.zcode/cli/config.json`
([below](#how-to-run-the-agent-with-a-set-of-mcp-servers)): it can do so only
in an isolated home, and a host-home launch with MCP servers fails. The facet
enum has no "partial" value to express that until Shared Agent Configuration
SAC-M2 adds one.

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
  the nearest `.env` walking upward and fills only variables the process does
  not have). No variable is ever taken from a repository `.env`: the list of
  variables a `.env` may assign is empty. That covers ZCode's own `ZCODE_*`
  settings (credential, location, endpoint, proxy `ZCODE_HTTP_PROXY`, CA
  `ZCODE_AGENT_CA_CERT`, tool binary paths `ZCODE_*_BINARY`), provider keys,
  and variables ZCode's runtime or the tools it spawns honour (`NODE_OPTIONS`,
  `LD_PRELOAD`, `BASH_ENV`, `GIT_*`). A ZCode process is **refused** (fail
  closed) when a `.env` in its working directory or any directory above it,
  along that path and its canonical path, contains an `=` or `:` (the loader
  accepts an assignment only as `KEY=value` or `KEY: value`), contains a
  `ZCODE_` name anywhere in its bytes (compared without regard to ASCII
  case), is not a regular file (a FIFO or a device, directly or through a
  symlink), is larger than 1 MiB, or cannot be read. A `.env` holding only
  comments and blank lines, or a directory named `.env`, is accepted. The
  error names the file and the variable or the reason. This holds for every
  ZCode process Agent Harbor starts, the session launch and the schema
  template run alike. The schema template run is made in a fresh mode-0700
  directory inside `agent-harbor/zcode-schema-template` in the caller's own
  cache directory; that parent is made mode 0700 and must be a directory
  owned by the caller that no other user can enter before the run directory
  is created in it. The launch working directory is made absolute and
  lexically normalized once, as ZCode resolves `--cwd`, and that one path is
  the directory checked, the child's working directory and `--cwd`. It must
  resolve to an existing directory when the launch is prepared; a launch
  whose working directory does not exist, or is not a directory, is refused.
  The check covers home too: a `.env` in the operator's home directory lies
  above every working directory under home, so a `~/.env` that assigns a
  variable or names a `ZCODE_` variable refuses every ZCode launch under
  home, and every schema template run when the cache directory is under home
  (the default `~/.cache`).
  Refusing is the secure default: the working tree may be untrusted, the
  check sits at the point of effect (the launch), and Agent Harbor neither
  ignores nor rewrites a file it does not own.
- Agent Harbor does not rely on ZCode to sanitize the environment of the
  tools it spawns. The schema template run starts from an empty environment
  and sets only `HOME`, `USERPROFILE`, `ZCODE_DATA_BASE_DIR` and `PATH`. A
  session launch starts from the caller's environment, so that the
  terminal, locale, `PATH` and sandbox settings the session needs reach
  ZCode, minus these variables; the launch's own variables are filtered the
  same way, and untrusted sources (a repository `.env`, above) cannot add to
  it:
  - every `ZCODE_*` variable except the ones the launch is meant to carry:
    `ZCODE_DATA_BASE_DIR`, which the adapter sets to the launch home, and
    ZCode's transport pair `ZCODE_HTTP_PROXY` and `ZCODE_AGENT_CA_CERT`,
    which the recorded launch forwards (§ Credential switching). The
    credential, location, endpoint, log and tool binary (`ZCODE_*_BINARY`)
    settings, and any `ZCODE_*` setting a later ZCode adds, are never
    inherited.
  - `NODE_OPTIONS`, which the Node runtime ZCode runs on reads at start-up.
  - `DOTENV_KEY`, which would make the loader read a `.env.vault` instead of
    the `.env`.
- Repository content never chooses a program or a configuration for ZCode
  or for a tool it runs. So a repository or workspace layer's
  `agent-config.env` gives ZCode none of these variables, consent or not:
  `PATH`, `HOME`, `ENV`, `BASH_ENV`, `EDITOR`, `VISUAL`, `PAGER`,
  `SSH_ASKPASS`, `OPENSSL_CONF`, `SSL_CERT_FILE`, `SSL_CERT_DIR`,
  `GIT_CONFIG`, `GIT_EXEC_PATH`, `GIT_SSH`, `GIT_SSH_COMMAND`,
  `GIT_PROXY_COMMAND`, `GIT_EXTERNAL_DIFF`, `GIT_PAGER`, `GIT_EDITOR`,
  `GIT_ASKPASS`, `PYTHONHOME`, `PYTHONPATH`, `PYTHONSTARTUP`, `PERL5OPT`,
  `PERL5LIB`, `RUBYOPT`, `RUBYLIB`, `XDG_CONFIG_HOME`, the generic proxies,
  `DOTENV_KEY`, and every `LD_*`, `DYLD_*`, `NODE_*` (`NODE_OPTIONS`
  included), `ZCODE_*`, `GIT_CONFIG_*` and `NPM_CONFIG_*` name, compared
  without regard to ASCII case. The launch report lists such a value
  `unsupported`, by name only. The operator's own layers, `--agent-flags`
  and the inherited environment are not restricted by this rule.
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
version-fragile; record per-version notes. Measured in
[ZCode-Session-File-Format.md](../../docs/research/ZCode-Session-File-Format.md).
The watcher polls SQLite (M8). The writer, `zcode_session/` (M10), trims a copy
of the store, or fills a schema template the binary makes. A dangling tool call
gets ZCode's own interrupted result.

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
Refresh carry-forward, re-projection on an account switch and the single
holder of a rotating login follow
[Credentials-Management.md § AH-Managed Agent Homes and Subscription Token Refresh](../Credentials-Management.md#ah-managed-agent-homes-and-subscription-token-refresh)
and [CRED-REQ6](../Credential-Automation.md#cred-req6-multi-executor-lineage-and-device-binding-safety),
as for every agent.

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
— OpenCode can resolve it. M22 of the campaign closed the gaps it had:

- `crates/ah-agents/src/opencode.rs` `provider_env_keys` maps `zai-coding-plan`
  and `zai` to `ZHIPU_API_KEY`, so an env-provided Z.ai key counts as an
  OpenCode provider credential and an exported one is blanked beside a held
  `zai-coding-plan` account.
- `native_model_policy::opencode_policy_model_for_provider` pins
  `<provider>/<model_defaults::ZAI>` for both, so an account launch on a fresh
  configuration runs GLM rather than OpenCode's own first choice (Zen).
- The mainland-China plan (`zhipuai-coding-plan`, `open.bigmodel.cn`) gets no
  `KeyPlan` for now: onboarding has no BigModel key route and that entry's key
  variable is unverified. ZCode's own `bigmodel` login reaches the mainland
  account; the question returns with credentials parity (M18).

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

### Measured behaviour (PoC, 2026-11-23)

Built from `v4.0.0` with Node 24.21.0 and pnpm 10.33.2 (`pnpm install`,
`pnpm bootstrap` and `pnpm build:zcode`). The final `build:zcode` packaging
step failed (`Missing @zcode/shared dist files. Run pnpm build:sea:prepare`),
but the CLI bundle `apps/zcode-cli/packages/cli/dist/zcode.cjs` was complete
and runs under `node`. Each run used a throwaway `HOME` = `USERPROFILE` =
`ZCODE_DATA_BASE_DIR`, a clean environment and a local Anthropic Messages
responder:

- `zcode --version` prints `0.18.0`. `--help` lists the flags used below; it
  documents `--json` but not `--output-format`, which still works.
- A `provider_config.json` with one `api-key` provider
  (`api.type: "anthropic-messages"`, `baseUrl: http://127.0.0.1:<port>`) and
  `defaultModelSelection` is accepted as written. A headless `--prompt` turn
  then starts with no onboarding and POSTs `/v1/messages` to that base URL
  (`x-api-key`, `anthropic-version: 2023-06-01`,
  `User-Agent: ZCode/0.18.0 ai-sdk/provider-utils/4.0.27 runtime/node.js/24`,
  plus `x-zcode-*` tracing headers). The selection defaults to
  `options.reasoningLevel: "max"`.
- With `--disallowed-tools "AskUserQuestion EnterPlanMode ExitPlanMode"` the
  request declares 42 tools: `Agent`, `Bash`, `Edit`, `Read`, `SendMessage`,
  `Skill`, `TaskOutput`, `TaskStop`, `TodoRead`, `TodoWrite`, `WebFetch`,
  `Write`, the session tools (`ListSessions`, `ReadSession`, `CreateSession`,
  `ForkSession`, `SendToSession`, `WaitSessions`, `InterruptSession`,
  `RenameSession`), `ListModels`, and bundled-plugin MCP tools
  (`mcp__node_repl__js`, `mcp__plugin_{documents,pdf,presentations,spreadsheets}_*`).
  The three named tools are absent.
- Output shapes:
  - `--output-format json` prints one **pretty-printed** (multi-line) object
    with `sessionId`, `traceId`, `turnId`, `response`, `usage`, `eventCount`
    and `projection`. A failed turn prints **nothing** on stdout, exits 1 and
    writes the error to stderr.
  - `stream-json` prints NDJSON: `session.titleUpdated`, `turn.started`,
    `session.updated`, `model.streaming`…, then `turn.completed` and a final
    `type: "result"` record shaped like the json result. A failed turn ends at
    `turn.failed`, whose `payload.error` carries `code`, `message`, `detail`
    and `underlyingErrorMessage`, with **no** `result` record (exit 1).
  - `text` prints the reply.
- Session ids are `sess_<uuid>`. The store and logs land in the synthetic home
  (`.zcode/cli/db/db.sqlite`, `.zcode/cli/log/zcode-<date>.jsonl`), together
  with `cli/memories/projects/<cwd-name>-<hash>/`, `cli/plugins/` and
  `cli/rollout/`.
- **Even in a synthetic home the CLI fetches its built-in catalogue from the
  CDN at startup** (stderr: `ZCode Built-in updated revision=48 source=CDN`).
  Under restricted egress the CDN host is reached only through the M17
  capture route, or not at all. M17 measures, per pinned version, whether a
  launch with the host unreachable still runs its turn; offline tests run with
  it unreachable only where it does.
- `ZCODE_HTTP_PROXY` carries the **model requests, even to a loopback
  endpoint** (`POST http://127.0.0.1:<port>/v1/messages` arrives at the proxy;
  `NO_PROXY` is ignored), and a refused or reset request is retried for
  minutes (`Cannot connect to API: read ECONNRESET`). The start-up CDN fetch
  does not use it. Measured 2026-11-24 with 0.18.0: so a proxy given through
  this variable must serve the model endpoint too (the MITM of M17 does), and a
  test that only wants to catch stray egress must not set it.
- The TUI takes no initial prompt: the CLI's positionals are subcommands
  (`tui`, `login`, `app-server`, …; `run.ts` `commandName`), so a prompt for
  an interactive session must be typed after the TUI is ready (M9).
- **The TUI has no first-run screens** in a synthetic home that holds only
  `.zcode/v2/provider_config.json` (no `cli/config.json`, no login, a fresh
  working directory): it opens straight at the prompt box (`Build` or the
  `--mode` given, `Type a prompt`, footer `<model> <provider> | max`) with a
  `Status: Ready.` side panel listing sub-agents, the six bundled MCP servers,
  modified files and todos. There is no locale, login or workspace-trust
  screen to bypass. Text typed into the box and Enter submit it; the reply
  renders above the box. (Measured 2026-11-24, 0.18.0, 160x45 tmux pane,
  `TERM=xterm-256color`. The `@zcode/tui` package must be built
  (`pnpm --filter @zcode/tui... build`) for a source build to have a TUI; `pnpm
bootstrap` builds only the headless bundle.)
- **The transcript's rows** (the basis of `output_matchers/zcode.rs`, M9;
  source `packages/tui/src/app-tool-components.tsx` and
  `app-tool-transcript.ts`, capture `crates/ah-agents/tests/fixtures/zcode/tui_lines.txt`):
  rows start at column 3. A tool row reads `Tool <Name> pending|running|completed|failed`,
  except `Read <path>` and `Edit <path>`, which carry the path as their
  title. Its input details follow at column 5 (`command: ls -la`), restored
  output under `output:` at column 7, an Edit's diff at column 8 (`1 - old`,
  `1 + new`), and a failed tool's error at column 3. A blank row separates
  blocks. A running turn shows a spinner row `⠙ esc to interrupt`. At 120
  columns and wider a 42-column sidebar shares each row on the right, so a
  terminal line can hold transcript and sidebar text, at least four blanks
  apart. The user's prompt is plain text at column 3 on a lighter background
  (`48;5;237` in the default dark theme), and a Bash tool shows its command
  but not its output while the session runs.
- **`AskUserQuestion` renders a structured picker**, so the native-TUI
  recognizer verdict is `StructuredChoice` (§ Agent-Question Automation, no
  longer provisional). The transcript shows `Tool AskUserQuestion pending`,
  and a box below it reads:

  ```text
  ┌─Question 1/1: Colour──────────────────────────────────────────┐
  │ Which colour should the invented widget be?                     │
  │ > (*) Teal - An invented first option                           │
  │   ( ) Amber - An invented second option                         │
  │   ( ) Other - Type a custom answer                              │
  │ Enter answers, s skips, o edits Other, Esc declines             │
  └─────────────────────────────────────────────────────────────────┘
  ```

  Arrow keys move the cursor; Enter then opens `Review answers`
  (`Colour: Amber`, `Enter submits, Tab edits, Esc declines`), and a second
  Enter submits. ZCode adds the `Other` row itself. The model receives Claude
  Code's answer text as the `tool_result`: `User has answered your questions:
"<question>"="<answer>". You can now continue with the user's answers in
mind.` (Measured with a scripted `AskUserQuestion` call, `--mode yolo`.)

- Without `--disallowed-tools` the first request declares 45 tools: the 24
  first-party ones (`Agent`, `AskUserQuestion`, `Bash`, `Edit`,
  `EnterPlanMode`, `ExitPlanMode`, `Read`, `SendMessage`, `Skill`,
  `TaskOutput`, `TaskStop`, `TodoRead`, `TodoWrite`, `WebFetch`, `Write`, the
  eight session tools and `ListModels`) and 21 bundled-plugin MCP tools. There
  is **no `Grep`, `Glob`, `Task` or `WebSearch`**. The file, shell, web, todo
  and question tools have Claude Code's argument shapes (`file_path`,
  `old_string`/`new_string`/`replace_all`, `command`/`description`/`timeout`/
  `run_in_background`, `questions`). The normalized capture is
  `crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/zcode/0.18.0/request.json`,
  canonicalized to `agent-requests/zcode/0.18.0/tools.json` (rebuilt on
  nixos-ci-bare-001 on 2026-11-24 from `v4.0.0`: `pnpm install` + `pnpm
bootstrap` with Node 24.21.0 and pnpm 10.33.2 produce the runnable
  `dist/zcode.cjs`; node-pty needs a C toolchain).

### Known issues and quirks

- Build-from-source only; Node 24 + pnpm; the `zcode` command name collides
  with the community `zcode-app-cli` — the health probe reports provenance as
  § Identifying the first-party agent defines it.
- No `--model` flag; model is file-configured.
- `yolo` still refuses tools with `alwaysAsk`, untrusted project hooks or a
  hook block; a refused tool can still end with exit code `0` — AH must judge
  success from events, not the exit status. From `stream-json` output AH
  reports a refused tool as a `warn` log event that names the tool and gives
  the reason; an error event means that the turn failed. A refusal alone does
  not fail the turn: the model reads it and may finish the work another way.
  The turn failed when the stream has `turn.failed`, or ends without a
  `result` record.
- In headless `--prompt` there is no approval client: tools needing approval
  fail (`ZCode requested permissions to use <Tool>, but you haven't granted it
yet.`; in `guarded`: `No permission client configured`). `AskUserQuestion`,
  `EnterPlanMode`, `ExitPlanMode` must be disallowed or answered by AH.
- Telemetry/product traffic to `zcode.z.ai`, `cdn-zcode.z.ai`, `chat.z.ai`
  besides the model API — the MITM route list must cover them (M17).
- The handbook is in Chinese; versions move fast (four tags in November 2026).

### Agent-Question Automation & Capability-Model Obligations

Status per obligation (1, 2, 4, 5 and 6 done in M12; 7 as its item states):

1. **`QuestionAgent::Zcode`** in
   `crates/ah-scenario-format/src/agent_question/capabilities.rs`, wired into
   `ALL`, `label`, `from_name`, `fixture_key` (`zcode`), `software_key` →
   `AgentSoftware::Zcode` (requires the variant first, M5).
2. **Capability descriptor.** Research evidence of a _genuine_ structured
   question tool: `AskUserQuestion` is a registered ZCode tool, alongside
   `EnterPlanMode`/`ExitPlanMode` (the handbook's unattended template disallows
   all three — 04-tools.md:21). The descriptor's question kinds,
   `max_questions`, option/header limits and whether it is plan-mode-only stay
   **TBD until fixtures are captured**; do not claim them from the docs.
   _Resolved from `agent-requests/zcode/0.18.0/tools.json` (M12):_ Claude
   Code's schema: 1–4 questions, 2–4 options each with a required
   description, `multiSelect`, a 12-character header, and an automatic
   `Other` for a free-form answer. The tool is declared in every mode, so it
   is not plan-mode-only, and it is surfaced natively only. The
   answer transport in the TUI is the on-screen picker; over headless
   `--prompt` there is no answering client (the tool fails) — so
   `surfaced_over` is `native_tui` only unless `app-server` proves otherwise.
3. **Fixtures** `agent-requests/zcode/<version>/tools.json` (or
   `request.json`) captured from a real run against the LLM API proxy, for
   each pinned version. No hand-written tool declarations.
4. **Native-TUI recognizer verdict: `StructuredChoice`**
   (`recognize_zcode`, screen-size-adaptive). The picker was observed on
   0.18.0 (§ Measured behaviour): a `Question i/n: <header>` box with radio
   rows, an added `Other` row and a `Review answers` step. `recognize_zcode`
   reads the text inside the box borders, because the sidebar shares the rows
   on a wide terminal. A multi-select picker shows `[x]`/`[ ]` rows. Answering
   the last question (`n/n`) needs one more Enter, for the review step
   (`RecognizedQuestion::review_step`): the tool result reaches the model only
   after it (measured).
5. **Golden screen** under `crates/ah-scenario-format/tests/golden-screens/`
   captured from the real TUI: `zcode_single_choice`, `zcode_multi_choice`
   and the negative `zcode_negative_review_answers` (80x24, 0.18.0).
6. **Mode entry.** Plan mode: `cli_flag` `--mode plan` at launch; in-session
   entry via the `EnterPlanMode` tool / TUI key chord _(measure)_; goal mode:
   `cli_flag` `--target` and `slash_command` `/goal`. Record each per version
   in the mode table; no substitution between mechanisms. _Recorded (M12):_
   the default mode is `build`, which asks before tools run (an unrestricted
   Agent Harbor launch passes `--mode yolo`), and plan mode is entered with
   `--mode plan`. Both come from `zcode --help` (0.18.0); `/mode plan` and
   `/goal` are the in-session commands it lists.
7. **`matrix_native_tui.rs`** entry: real `zcode` asks a genuine
   `AskUserQuestion`, parked by the M12 pipe, answered by both human and
   Manager paths; tracked skip (`ci_skip_tracker`) when the binary is absent.
   _Manager path done (M12):_ `e2e_native_tui_question_real_agent_zcode`
   passes against the real 0.18.0 TUI on the Manager (auto-answer) path. The
   human path (the picker answered by keys a person types through the
   recorder) has no passing run yet; the obligation is met when both do (_amended
   2026-12-02, ☐ proposed_). The review step's
   Enter has to wait for the `Review answers` panel: written with the answer,
   it is lost, so the recorder pipe sends it once the panel is on screen.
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
