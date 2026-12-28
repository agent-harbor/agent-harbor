---
title: Shared Agent Configuration — Agent-Specific Settings
status: proposed
last_updated: 2026-12-04
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy cursorcli Qwen qwen Antigravity opencode keymap autopilot kimi KIMI sysadmin envrc toolPermission keybindings jsonc readwrite -->

# Agent-specific settings and the native pass-through

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> [SAC-AREQ4](README.md#sac-areq4-agent-specific-configuration-concepts-have-agent-harbor-configuration-values-too),
> SAC-AREQ3 and SAC-AREQ5.

By the [shared-first rule](README.md#shared-first), a concept two or more
supported agents have is a shared key on another page. This page holds the
rest of the survey's
[Agent-Specific-Concepts.md](../../docs/research/Agent-Configuration-Survey-2026-12/Agent-Specific-Concepts.md):

- **Agent-specific keys**, `agent-config.agents.<agent>.<concept>`, for the
  studied concepts that exactly one agent has. `ah config set` validates them.
- **The native pass-through**, `agent-config.agents.<agent>.native`, for any
  setting in the agent's own key names: the concepts the survey marks
  _pass-through only_, settings the agent adds later, and a shared concept set
  in the agent's vocabulary for that agent alone.
- **Concepts Agent Harbor owns**, which have neither, and the Agent Harbor key
  that configures each.

The per-agent form of a shared key (`agent-config.agents.<agent>.<shared key>`)
is defined by [README § Per-agent forms and precedence](README.md#per-agent-forms-and-precedence),
not here.

## The agent table

`agent-config.agents.<agent>` holds the per-agent forms of the shared keys, the
per-agent-only keys of Session-Settings.md (`model`, `fallback-models`,
`secondary-model`, `keymap`), the keys of this page, `native` and
`native-files`.

`<agent>` is the agent's configuration name, below. `crush` and `kimi` are
reserved for the launchers to come: their tables are specified below, and until
a launcher exists they fail validation as an unknown agent, as any other name
does.

Each agent's table refuses unknown keys, so a key of one agent set under
another (`agents.claude.model-verbosity`) is an error naming both. The GUI
applications `cursor` and `antigravity` have no session-private settings
file: their production launches reach the user's own application, which
takes no setting of the session's
([README.md § Delivery](README.md#delivery-where-translated-artifacts-go)).
Every key here is reported for them with the facet's reason:
`unsupported(no-session-private-location)`, or `unverified` where no run has
measured it. The one exception is `managed-home`, a setting of the launcher
rather than of the application
([The GUI applications](#the-gui-applications-cursor-antigravity)).

### Agent names

Shared Agent Configuration names an agent the same way wherever it names one:
the `<agent>` of `agent-config.agents.<agent>` and of
`agent-config.model-tiers.<tier>.<agent>`, and every `agents = [...]` list of
an item (commands, skills, rules, subagents, hooks, MCP and LSP servers,
output styles). The names follow the **`-cli` rule**:

- the bare product name is the GUI application: `cursor` is Cursor (the
  editor), `antigravity` is Antigravity (the editor);
- `<name>-cli` is the command-line agent: `cursor-cli`, `antigravity-cli`;
- `<name>-gui` and `<name>-app` are aliases of the GUI application;
- the vendor's own binary name is an alias of the agent it launches.

An agent whose name is its binary's name (`claude`, `codex`, `goose`, …) has
no other spelling under the rule.

| Agent              | Name              | Aliases                                      |
| ------------------ | ----------------- | -------------------------------------------- |
| Claude Code        | `claude`          | `claude-code`                                |
| Codex CLI          | `codex`           |                                              |
| Gemini CLI         | `gemini`          |                                              |
| Qwen Code          | `qwen`            |                                              |
| GitHub Copilot CLI | `copilot`         |                                              |
| Cursor CLI         | `cursor-cli`      | `cursor-agent` (its binary)                  |
| OpenCode           | `opencode`        |                                              |
| Amp                | `amp`             |                                              |
| Goose              | `goose`           |                                              |
| Grok Build         | `grok`            |                                              |
| Antigravity CLI    | `antigravity-cli` | `agy` (its binary)                           |
| Muse               | `muse`            |                                              |
| ZCode              | `zcode`           |                                              |
| MiniMax Code       | `minimax-code`    | `mcode` (its binary)                         |
| Cursor (GUI)       | `cursor`          | `cursor-gui`, `cursor-app`, `grok-build-app` |
| Antigravity (GUI)  | `antigravity`     | `antigravity-gui`, `antigravity-app`         |

These names are not the launcher's. `ah <agent>` and `--agent` keep each
vendor binary's name, because that is what the user types already: `ah cursor`
runs the Cursor CLI and `ah agy` the Antigravity CLI. In configuration,
`cursor` is the Cursor GUI (the launcher's `ah cursor-gui`), and the Cursor
CLI is `cursor-cli` or its binary-name alias `cursor-agent`; `antigravity` is
the Antigravity GUI (`ah antigravity`), and the Antigravity CLI is
`antigravity-cli` or its binary-name alias `agy`.

A GUI application distributed under another name keeps its configuration
name, and the distribution's name becomes a distinct alias only when no
other agent answers to it. Cursor is also distributed as "Grok Build" (the
Homebrew cask `grok-build-app`, with Cursor's bundle identifier): in
configuration it is `cursor`, and `grok-build-app` is an alias of it (the
operator's decision of 2026-12-18, "Add a distinct alias"). `grok-build`, the
command-line shim that distribution installs, is not: the launcher already
reads `grok-build` as Grok Build (`grok`), xAI's command-line agent, and an
alias never names two agents. The launcher finds the application by its
bundle identifier, not by its name
([Cursor-Launcher.md § The Cursor GUI under SAC-M9](../Cursor-Launcher.md#the-cursor-gui-under-sac-m9)).

A name is matched exactly: no case folding, and none of the launcher's other
spellings (`cursorcli`, `anti-gravity`). Any other name fails validation,
listing the names. An alias is read as its agent's name, which is what the
schema, the launch report and `ah config --explain` show. Two spellings of one
agent in one layer (`cursor` and `cursor-gui`, or `model-tiers.fast.agy` and
`model-tiers.fast.antigravity-cli`) are a fault of the layer, reported at the
second spelling; in different layers they are one agent's values, merged by
precedence. (SAC-M12, approval: pending.)

**Merge.** A scalar or array key resolves by layer precedence; an array is
replaced whole. A keyed map (`formatters.<name>`, `model-aliases.<name>`)
follows the named-item rules of [README § The model](README.md#the-model).
Keys marked **U** are terminal presentation, read from the user's own layers
only, as `agent-config.ui.*` is
([Session-Settings.md § Terminal presentation](Session-Settings.md#terminal-presentation)).

**Security.** Keys marked **SC** run code, widen what the agent may touch, or
loosen its approval. They follow [README § Security](README.md#security): a
value a repository or workspace layer introduces or changes needs consent,
keyed by its dotted key with its canonical JSON as the text, and under a
third-party grant it is refused (`third_party_repo_agent_config_forbidden`).
Keys marked **T** are honoured only from the `configured` tier (the system
and user files, the database layers and a workspace file at its enrolled
revision): a value from any other layer, the invoking user's environment,
managed file, `--config` and command-line overrides included, is ignored and
reported by `ah config --explain-security`, and no consent admits it
([Configuration.md § Security-critical keys and the monotonic policy floor](../Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)).

**Agent-native approval modes.** The per-agent form of
`agent-config.permissions.approval-mode` is
`agents.<agent>.permissions.approval-mode`
([Permissions.md](Permissions.md#keys)), and takes the neutral values. For
the agents below, `agents.<agent>.approval-mode` takes the agent's own extra
values: Antigravity `proceed-in-sandbox` and `strict`, ZCode `guarded`,
MiniMax `smart`, Crush `sysadmin`. Set, it is the most specific form of the
approval mode for that agent. It is security-critical: from a repository or
workspace layer it always needs consent, since it has no place in the neutral
order. (SAC-M12, approval: pending: a neutral value in
`agents.<agent>.approval-mode` would be a second spelling of the per-agent
form, so that key takes the agent's own values only.)

## The native pass-through

`agent-config.agents.<agent>.native` is a table in the shape of the agent's
**native target**, the session-private settings document its table names.
`agent-config.agents.<agent>.native-files.<id>` does the same for the agent's
other settings files, with the `<id>`s its table lists (OpenCode and Kimi
`tui`, Cursor `sandbox`, Antigravity `keybindings`, MiniMax `tui`).

```toml
[agent-config.agents.codex.native]
hide_agent_reasoning = true
features.unified_exec = true

[agent-config.agents.amp.native]
"amp.terminal.copyOnSelect" = true        # Amp's keys are flat dotted strings

[agent-config.agents.claude.native]
autoCompactWindow = 160000                # the shared concept compaction.threshold, Claude Code only
```

**Values.** TOML values are converted to the native format: JSON for JSON and
JSONC targets, YAML for YAML targets, TOML unchanged. A TOML date or time has
no JSON or YAML form and is a validation error. A quoted TOML key is one path
segment, so Amp's `"amp.showCosts"` stays one key.

**Merge across layers.** Per leaf: a leaf is a scalar or an array, and a
higher layer's leaf replaces a lower layer's, and any lower leaf above or
under it. Arrays are replaced whole.
`ah config agent-config.agents.<agent>.native --explain` shows each leaf and
its layer.

**Merge into the native target.** The launcher builds the target as it does
today, applies the shared, per-agent and agent-specific keys, then merges the
`native` leaves into the result:

- **A leaf for a shared concept** (its path is a native form a shared key
  writes for this agent) is the most specific form of that concept for this
  agent and wins
  ([README § Per-agent forms and precedence](README.md#per-agent-forms-and-precedence)).
  It is delivered to this agent only; the shared value still reaches every
  other agent, and the launch report shows the shared value as shadowed here.
- **A launcher-owned leaf** (a path each agent's table lists as
  launcher-owned: the session's credentials, endpoint, recording hooks, trust
  and unattended mode) is equal to, under or above a path the launcher
  writes. It is never delivered, and is reported `ignored (launcher-owned)`:
  the resolver drops it before it could need consent, from the one table
  `ah_config_types::agent_config::launcher_owned` holds, and the launchers
  read the same table (Claude Code drops those paths from the session's
  settings document before merging it into its own, keeping `statusLine`,
  the form of `ui.status-line` it chains; Codex drops a `-c` at or under such
  a path). A launcher-owned path that is launcher-owned only in some launches
  (Cursor's `network.useHttp1ForAgent` with a custom endpoint) is not in the
  table.
- **Every other leaf** is delivered as written. Agent Harbor does not know every
  agent's schema, so a misspelled native key is delivered and the agent's own
  validation decides. The exception is the Cursor CLI, which discards its whole
  `cli-config.json` (the launcher's settings included) on one unknown or
  invalid value: its leaves are delivered only when the
  [configuration facet](README.md#capability-facets-and-the-launch-report)
  lists their path for the installed version, and are otherwise reported
  `ignored (unknown to cursor-agent <version>)`.

A native leaf for a concept a shared key covers is subject to that key's
delivery: a `native.hooks` entry for Claude Code is registered as written, not
through the hook shim, so it gets none of the shim's translation and is not
ordered with Agent Harbor's own hooks; the launch report says so.

**Security.** Every native leaf is security-critical: an agent's settings
include credential helpers, provider URLs and commands it runs. A leaf from a
trusted scope applies. A leaf from a repository or workspace layer needs the
user's consent, keyed `agent-config.agents.<agent>.native.<dotted path>` with
the leaf's canonical JSON as the text, re-asked when the value changes. Under a
third-party grant it is refused. A repository cannot pin `native`. This is what
keeps a native leaf for a security-critical shared concept (hooks,
permissions, the agent's sandbox) from bypassing that concept's consent.

## Delivery

Serves: SAC-AREQ3, SAC-AREQ4.

Every value here is delivered by [README § Delivery](README.md#delivery-where-translated-artifacts-go):
a launch argument, a session-private file the launch names (`--settings`,
`-c`, `OPENCODE_CONFIG_CONTENT`, `--settings-file`), or a file in a home the
launcher owns for the session (`CODEX_HOME`, `GROK_HOME`, `COPILOT_HOME`,
`GEMINI_CLI_HOME`, `KIMI_CODE_HOME`, an Agent Harbor–managed home). Never into a
file the repository tracks, and never into the agent's real user
configuration: when the session shares the user's home and the agent offers no
session-private location, each value is `unsupported(no-session-private-location)`.

Values whose only native form is a project file (Cursor's
`.cursor/worktrees.json`) use delivery rule 3.

## Launch report and configuration facet

Serves: SAC-AREQ3, SAC-AREQ4, SAC-AREQ5.

Support for each key here, and for `native` and each `native-files.<id>`, is
read from the [configuration facet](README.md#capability-facets-and-the-launch-report)
of the Agent Capability Model, per agent version. A leaf for a shared concept
is delivered last into the same document or argument list as the shared key's
value, so the shared value's line is reported `ignored`, shadowed by the
leaf, for that agent only. `native` is `supported` when
the agent version has the session-private target, `unsupported` otherwise.
The launch report lists each key and each native leaf with its result, the
native key it became, its layer and the form that supplied it.

```text
$ ah agent-config preview --agent codex
model-verbosity            delivered  model_verbosity = "low"              agents.codex (user layer)
web-search                 delivered  web_search = "disabled"              agents.codex (user layer); shared value "live" (repo layer) shadowed
native.hide_agent_reasoning delivered -c hide_agent_reasoning=true         native (user layer)
native.model_provider      ignored    launcher-owned                       native (user layer)
```

## Per-agent keys

Each table lists the agent-specific keys (prefix
`agent-config.agents.<agent>.`), then the native target and the
launcher-owned native paths. The tables are a snapshot of the configuration
facet from the survey's documentation and source on 2026-12-04. Measured on
2026-12-08 (SAC-M12, approval: pending), each in effect in the installed
agent and `supported` from that version: Claude Code `language` (2.1.322: the
request carries "Always respond in <language>"), Codex `model-verbosity`
(0.167.1: the request's `text.verbosity`), OpenCode `formatters.<name>`
(1.19.5: the formatter rewrote the file the model's `write` created), Grok
`goal` (1.0.77: `false` turns `/goal` mode off; `true` is its default), MiniMax
`prompt-mode` (0.7.6: a different system prompt per mode; `exec` only),
Copilot CLI `start-mode` (1.0.40, the repository's development-shell pin,
through its BYOK provider with no GitHub login: `--mode autopilot` puts the
autopilot block in the request, while `defaultMode` in `settings.json` has no
effect in that version, so 1.0.40's form is the flag; from 1.0.105 the
documented `defaultMode` stays unverified), Goose `builtin-extensions`
(1.50.1, the development-shell pin: `--with-builtin memory` offers the model
the `memory__*` tools; the Goose launcher now passes agent-config's launch
arguments). Every other key is `unverified` with the documented form, which
delivers nothing: Qwen Code is not installed on the measuring host,
Cursor CLI, Antigravity CLI and MiniMax Code's other keys need a login, ZCode
is never run, and the rest were not measured. The native pass-through was
measured in effect for Amp (`amp.permissions` in `--settings-file`, read back
by `amp permissions test`) and Muse (`-c run.subagent_delegation_mode="off"`).

### Claude Code (`claude`)

| Key                       | Type                                                                                  | Meaning                                                 | Native target            |
| ------------------------- | ------------------------------------------------------------------------------------- | ------------------------------------------------------- | ------------------------ |
| `language`                | string                                                                                | Language Claude answers in                              | `language`               |
| `thinking`                | bool                                                                                  | Extended thinking on or off                             | `alwaysThinkingEnabled`  |
| `spinner-tips-override` U | table: `tips` (array), `label`, `exclude-default` (bool)                              | Own tips under the spinner                              | `spinnerTipsOverride`    |
| `spinner-verbs` U         | table: `verbs` (array), `mode` (`append` \| `replace`)                                | Own spinner verbs                                       | `spinnerVerbs`           |
| `worktree`                | table: `base-ref` (`fresh` \| `head`), `symlink-directories`, `sparse-paths` (arrays) | How `--worktree` and background sessions make worktrees | `worktree.*`             |
| `plans-directory`         | path                                                                                  | Where plan mode writes plans                            | `plansDirectory`         |
| `git-instructions`        | bool                                                                                  | Keep the built-in commit and PR guidance                | `includeGitInstructions` |

Native target: the `--settings` document. Launcher-owned: `apiKeyHelper`,
`disableAllHooks`, `permissions.defaultMode` (tool-restricted launches),
`statusLine` (the launcher chains the user's), the session home's
`~/.claude.json`.

### Codex CLI (`codex`)

| Key                       | Type                                                              | Meaning                       | Native target             |
| ------------------------- | ----------------------------------------------------------------- | ----------------------------- | ------------------------- |
| `model-reasoning-summary` | `auto` \| `concise` \| `detailed` \| `none`                       | Reasoning summary detail      | `model_reasoning_summary` |
| `model-verbosity`         | `low` \| `medium` \| `high`                                       | Output length                 | `model_verbosity`         |
| `file-opener` U           | `vscode` \| `vscode-insiders` \| `windsurf` \| `cursor` \| `none` | Scheme of clickable citations | `file_opener`             |

Native target: `$CODEX_HOME/config.toml`, or one `-c` per leaf. Launcher-owned:
`developer_instructions`, `hooks.state`, `compact_prompt` (while Agent Harbor
observes compaction), `model_provider`, `model_providers`, `openai_base_url`,
`chatgpt_base_url`, `projects`, `profile`, `tui.alternate_screen`, and the
`responses_websockets` features.

### Gemini CLI (`gemini`)

| Key                    | Type                          | Meaning                     | Native target                       |
| ---------------------- | ----------------------------- | --------------------------- | ----------------------------------- |
| `model-aliases.<name>` | table in Gemini's alias shape | A named model configuration | `modelConfigs.customAliases.<name>` |

Native target: the session's system settings
(`GEMINI_CLI_SYSTEM_SETTINGS_PATH`, the document SAC-M7 delivers session
settings in; SAC-M12, approval: pending). Launcher-owned:
`general.disableAutoUpdate`, `general.enableAutoUpdate`,
`general.disableUpdateNag`, `ide`, `security.auth`, `security.folderTrust`.

### Qwen Code (`qwen`)

| Key           | Type                                                      | Meaning                                                   | Native target                                                |
| ------------- | --------------------------------------------------------- | --------------------------------------------------------- | ------------------------------------------------------------ |
| `side-models` | table: `vision`, `compaction`, `image`, `voice` (strings) | Models for those side tasks (`fast` is `secondary-model`) | `visionModel`, `compactionModel`, `imageModel`, `voiceModel` |

`side-models.fast`, Qwen's `fastModel` as studied among its side models, was
promoted with Kimi Code's secondary model to `agents.<agent>.secondary-model`.
It is accepted for one release as the deprecated alias of
`agents.qwen.secondary-model`; each use is reported deprecated by `ah config`
and the launch report, and a layer setting both is a fault (SAC-M12,
approval: pending).

Native target: the session home's `~/.qwen/settings.json`. Launcher-owned:
`ide`, `security.folderTrust`. `tools.approvalMode`, which the launcher writes
today, is the native form of the approval mode, not launcher-owned.

### GitHub Copilot CLI (`copilot`)

| Key                       | Type                                        | Meaning                                         | Native target               |
| ------------------------- | ------------------------------------------- | ----------------------------------------------- | --------------------------- |
| `start-mode`              | `interactive` \| `autopilot`                | Start mode (`plan` is `approval-mode = "plan"`) | `defaultMode`               |
| `max-autopilot-continues` | integer                                     | Autonomous continuations                        | `--max-autopilot-continues` |
| `auto-tier`               | `efficiency` \| `balance` \| `intelligence` | Routing tier for `model = "auto"`               | `autoTier`                  |
| `secret-env-vars`         | array of variable names                     | Redacted from shell and MCP environments        | `--secret-env-vars`         |

Native target: `$COPILOT_HOME/settings.json`. Launcher-owned:
`trustedFolders`, `autoUpdate`, `stream` (headless and custom-endpoint
launches), and every key of `config.json`.

### Cursor CLI (`cursor-cli`, alias `cursor-agent`)

| Key                   | Type                                                 | Meaning                                   | Native target                             |
| --------------------- | ---------------------------------------------------- | ----------------------------------------- | ----------------------------------------- |
| `worktree-setup` (SC) | table: `all`, `unix`, `windows` (arrays of commands) | Commands run when Cursor makes a worktree | `.cursor/worktrees.json`, delivery rule 3 |
| `http1`               | bool                                                 | HTTP/1.1 for the agent stream             | `network.useHttp1ForAgent`                |

Native target: `cli-config.json` of the session's `CURSOR_CONFIG_DIR`;
`native-files.sandbox` is `sandbox.json`. Launcher-owned: `version`,
`privacyCache`, and `network.useHttp1ForAgent` with a custom endpoint.

### OpenCode (`opencode`)

| Key                      | Type                                                                                     | Meaning                           | Native target      |
| ------------------------ | ---------------------------------------------------------------------------------------- | --------------------------------- | ------------------ |
| `formatters-enabled`     | bool                                                                                     | `false` turns every formatter off | `formatter: false` |
| `formatters.<name>` (SC) | table: `command` (argv, `$FILE`), `extensions` (array), `environment` (table), `enabled` | A formatter run after an edit     | `formatter.<name>` |
| `share` (SC, monotonic)  | `disabled` \| `manual` \| `auto`                                                         | Session sharing as public links   | `share`            |

Native target: the session's `OPENCODE_CONFIG` file (the document SAC-M7
delivers session settings in, merged by OpenCode with the launcher's
`OPENCODE_CONFIG_CONTENT`; SAC-M12, approval: pending); `native-files.tui` is
the session's `OPENCODE_TUI_CONFIG` file. Launcher-owned: `provider.local` / `providers.local`, `autoupdate` /
`update`.

### Amp (`amp`)

No agent-specific key: every studied Amp concept is shared. Native target: the
session's `settings.json` (or `--settings-file`), flat dotted keys.
Launcher-owned: `amp.url`, `amp.updates.mode`.

### Goose (`goose`)

| Key                       | Type                              | Meaning                                       | Native target                                                          |
| ------------------------- | --------------------------------- | --------------------------------------------- | ---------------------------------------------------------------------- |
| `builtin-extensions` (SC) | array of built-in extension names | Goose's built-in tool sets beyond `developer` | `--with-builtin` per name (`goose run`); `extensions.<name>` otherwise |
| `recipe-paths` (SC)       | array of paths                    | Where recipes are found                       | `GOOSE_RECIPE_PATH`                                                    |
| `recipe-repo` (SC)        | `owner/repo`                      | Recipes from a GitHub repository              | `GOOSE_RECIPE_GITHUB_REPO`                                             |
| `search-paths` (SC)       | array of paths                    | Extra `PATH` directories for extensions       | `GOOSE_SEARCH_PATHS`                                                   |

Native target: the session home's `~/.config/goose/config.yaml` (its keys are
the `GOOSE_*` names). Launcher-owned: `GOOSE_PROVIDER`, `GOOSE_MODEL`,
`active_provider`, `providers`, `GOOSE_PATH_ROOT`, `GOOSE_WORKING_DIR`,
`GOOSE_DISABLE_KEYRING`. `goose run --no-profile` does not read `config.yaml`
extensions, so the launcher passes built-ins as flags.

### Crush (`crush`, reserved)

| Key                                  | Type                                                                                      | Meaning                                        | Native target                                      |
| ------------------------------------ | ----------------------------------------------------------------------------------------- | ---------------------------------------------- | -------------------------------------------------- |
| `approval-mode` (SC)                 | neutral modes, plus `sysadmin`                                                            | `sysadmin` also runs dangerous commands        | `option default-mode`                              |
| `dangerous-commands` (SC, monotonic) | table: `block`, `safe`, `unblock` (arrays of commands)                                    | Edits the built-in dangerous-command lists     | `permissions block` / `safe` / `unblock`           |
| `prompts.<name>`                     | file reference; `<name>` one of `coder`, `task`, `plan`, `summary`, `title`, `initialize` | Replaces a built-in prompt                     | `option prompt <name> <path>`                      |
| `provider-catalog`                   | table: `auto-update`, `defaults` (bool)                                                   | Updates or disables the built-in provider list | `option provider-auto-update`, `default-providers` |

`dangerous-commands` is `unverified` (SAC-M11 measurement, 2026-12-07;
approval: pending): Crush 0.105.0 refuses `option dangerous-commands` as an
unknown key, and no `permissions block`/`safe`/`unblock` form was observed
accepted
([Promoted-Keys-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md),
note 33).

Native target: the `crush.json` shape, written beside the session `crushrc`
that `CRUSH_GLOBAL_CONFIG` names. Agent Harbor generates the `crushrc` itself,
quoting every value; nothing from configuration is executed as shell text.

### Antigravity CLI (`antigravity-cli`, alias `agy`)

| Key                         | Type                                                     | Meaning                                        | Native target                              |
| --------------------------- | -------------------------------------------------------- | ---------------------------------------------- | ------------------------------------------ |
| `approval-mode` (SC)        | neutral modes, plus `proceed-in-sandbox`, `strict`       | agy's tool-permission posture                  | `toolPermission`, replacing the launcher's |
| `artifact-review` (SC)      | `asks-for-review` \| `agent-decides` \| `always-proceed` | Whether plans and artifacts wait for review    | `artifactReviewPolicy`                     |
| `non-workspace-access` (SC) | bool                                                     | Tools may touch any path outside the workspace | `allowNonWorkspaceAccess`                  |

Native target: the session home's `~/.gemini/antigravity-cli/settings.json`,
merged into the launcher's object; `native-files.keybindings` is
`keybindings.json`. Launcher-owned: `trustedWorkspaces`, `model`,
`enableTelemetry`, `agentMode`, and `cache/onboarding.json`.

### Grok Build (`grok`)

| Key               | Type                                                        | Meaning                               | Native target                                             |
| ----------------- | ----------------------------------------------------------- | ------------------------------------- | --------------------------------------------------------- |
| `load-envrc` (SC) | bool                                                        | Inject `.envrc` variables into bash   | `[session] load_envrc`                                    |
| `goal`            | bool                                                        | `/goal` mode                          | `[goal] enabled`                                          |
| `worktree-mode`   | table: `new-session`, `fork` (`ask` \| `always` \| `never`) | Worktrees for new and forked sessions | `[hints] new_session_worktree_mode`, `fork_worktree_mode` |

Native target: `$GROK_HOME/config.toml`; custom sandbox profiles go in
`native-files.sandbox` (`sandbox.toml`). Launcher-owned: `[ui]
permission_mode`, `[ui] yolo`, `[hints] project_picker_disabled`,
`[endpoints]`, the launcher's own `[model.<id>]`, `[folder_trust]`, `[cli]
auto_update`.

### Muse (`muse`)

No agent-specific key: its sandbox, permission profiles and approval judge are
native forms of `agent-config.agent-sandbox` and
`agent-config.permissions.approval-mode` (`auto` is `:auto-review` with the
judge on), and its other studied concepts are shared. Native target: one `-c
KEY=JSON` per leaf. Launcher-owned: `schema_version`, `endpoint_transport`,
`--trust-workspace`, `--worktree`.

### ZCode (`zcode`)

| Key                  | Type                             | Meaning                                   | Native target                       |
| -------------------- | -------------------------------- | ----------------------------------------- | ----------------------------------- |
| `approval-mode` (SC) | neutral modes, plus `guarded`    | Dangerous commands need per-call approval | `--mode`                            |
| `features`           | table: `skill`, `plugins` (bool) | Turns those subsystems on or off          | `features.skill`, `plugins.enabled` |
| `locale` U           | `auto` \| `en-US` \| `zh-CN`     | Interface language                        | `ui.locale`                         |

Native target: the session's `~/.zcode/cli/config.json`. Launcher-owned:
`features.mcp`, `hooks.enabled`, and `v2/provider_config.json`.

### MiniMax Code (`minimax-code`, alias `mcode`)

| Key                  | Type                              | Meaning                              | Native target                                               |
| -------------------- | --------------------------------- | ------------------------------------ | ----------------------------------------------------------- |
| `approval-mode` (SC) | neutral modes, plus `smart`       | Risk-classifying approvals           | `permissionMode: auto`; `--permission smart` (exec)         |
| `model-source`       | `token_plan` \| `minimax_api_key` | Which MiniMax credential pays        | `minimaxModelSource`; launcher-owned with a custom endpoint |
| `model-variant`      | string                            | Model variant                        | `defaultModelVariant`                                       |
| `prompt-mode`        | `tui` \| `coding` \| `work`       | System-instruction set (`exec` only) | `--prompt-mode`                                             |
| `data-contribution`  | bool                              | Share session data with the vendor   | `dataContribution.enabled`; the launcher's default `false`  |

Native target: the session's `$MINIMAX_DATA_DIR/config.yaml`;
`native-files.tui` is `tui/tui-settings.json`. Launcher-owned:
`custom_provider.<launcher id>`, `MAVIS_*` and `MCODE_*` locations.

### Kimi Code (`kimi`, reserved)

| Key                     | Type    | Meaning             | Native target                          |
| ----------------------- | ------- | ------------------- | -------------------------------------- |
| `max-attempts-per-step` | integer | Retries of one step | `[loop_control] max_attempts_per_step` |

Native target: `$KIMI_CODE_HOME/config.toml`; `native-files.tui` is
`tui.toml`. Launcher-owned (for the launcher to come): `[providers]`,
`default_model`, `[workspace]`, `update_channel`.

### The GUI applications (`cursor`, `antigravity`)

| Key              | Type | Meaning                                                   | Native target |
| ---------------- | ---- | --------------------------------------------------------- | ------------- |
| `managed-home` T | bool | Launch on the Agent Harbor-managed home (default `false`) | none          |

[status:proposed] (SAC-M17) A setting of the launcher, not of the
application: it chooses the home the application runs with
([README § An opt-in managed home for the GUI applications](README.md#an-opt-in-managed-home-for-the-gui-applications)).
It is the only agent-specific key of either table.

## Concepts Agent Harbor owns

Serves: SAC-AREQ4. Studied concepts with no key in `agent-config`, and the
Agent Harbor key that configures each. Their native keys are launcher-owned.

| Concept                                      | Agents                                                            | Configured by                                                                                                                                                                                                                                                                                                   |
| -------------------------------------------- | ----------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Folder and workspace trust                   | Codex, Gemini, Qwen, Copilot, Cursor, agy, Grok, Muse, Kimi       | The launcher, per session: unattended launches trust the workspace because no one can answer the prompt; interactive ones show it, and `manager.auto-answer` decides whether Agent Harbor answers it. What a repository may add is decided per value by the consent of [README § Security](README.md#security). |
| Self-update and release channel              | Gemini, Qwen, Copilot, OpenCode, Amp, Grok, Kimi, Claude Code     | `[upgrades]` and the installed agent version ([Live-Upgrades.md](../Live-Upgrades.md)); the launcher turns self-update off so a session's executable does not change under it.                                                                                                                                  |
| Named settings profiles                      | Codex (`--profile`)                                               | Agent Harbor's layers: a `--config <file>` holding `agent-config.agents.codex.*`, or an [execution profile](../Execution-Profiles.md).                                                                                                                                                                          |
| Plugins and marketplaces                     | all                                                               | An Extension's `[[plugins]]` and `extensions.<name>.enabled` ([Extensions.md](../Extensions.md#the-extension-model)).                                                                                                                                                                                           |
| Credential store, keyring, provider endpoint | Goose keyring, Codex and Grok providers, MiniMax with an endpoint | `[credentials]` and `--llm-api` / `[llm-proxy]`.                                                                                                                                                                                                                                                                |
| Session worktree at launch                   | Muse `--worktree`                                                 | The session's workspace: `ah task` and an execution profile's `working-copy-mode`.                                                                                                                                                                                                                              |

## Verification each agent needs

For each agent, the test launches it through Agent Harbor with one value of
every agent-specific key and a few native leaves, and asserts:

- **The artifact**: the native target or argv equals a golden file, and the
  agent's own offline validator accepts it where one exists (`codex doctor`,
  `grok inspect`, `kimi doctor config`, `opencode debug config`, Gemini's
  `settings.schema.json`, Copilot's settings key list, `muse exec --provider
echo -c`). ZCode is checked against its documentation and source only;
  `zcode` is never run. MiniMax and Antigravity check nested values only after
  login, so their facet entries stay `unverified` until a logged-in run.
- **The effect**, for one representative key per agent with one: Claude
  `language`, Codex `model-verbosity`, Copilot `start-mode`, Cursor `http1`,
  OpenCode `formatters.<name>`, Goose `builtin-extensions`, agy
  `artifact-review`, Grok `goal`, ZCode `locale`, MiniMax `prompt-mode`; and
  for Amp and Muse, one native leaf. The effect is observed in the model
  request (Agent Harbor's LLM proxy capture) or the agent's own state, not only
  in the written file.
- **The precedence**: a native leaf for a shared concept reaches this agent
  only, and the shared value reaches the others.
- **The refusals**: a launcher-owned leaf is absent from the delivered target,
  the argv equals that of a launch without it, and the report names the
  reason.
- **The real configuration is untouched**: in a launch that shares the user's
  home, nothing is written under the agent's real user directory.

Each measured result is recorded in the configuration facet for the agent
version it was measured on.
