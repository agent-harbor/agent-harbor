---
title: Shared Agent Configuration — Session Settings
status: proposed
last_updated: 2026-12-08
---

<!-- cspell:words crushrc xhigh websearch webfetch goosehints geminiignore cursorignore crushignore qwenignore gooseignore cursorindexingignore aiignore agentignore MOIM qwenlm opusplan keybinds geminicli elicitations customisation autoinvoke aaif -->

<!-- cspell:words Zcode zcode Minimax minimax mcode agy Qwen qwen Antigravity opencode geminiignore qwenignore cursorignore crushignore xhigh -->

# Session settings

> ☐ Proposed. Part of [Shared Agent Configuration](README.md). Serves
> SAC-AREQ2 and SAC-AREQ3.

Settings that shape a whole session rather than adding a named item. They are
ordinary preferences unless marked security-critical. Every key here also has
a per-agent form, `agent-config.agents.<agent>.<key>`, that configures only
that agent ([README § Per-agent forms](README.md#per-agent-forms-and-precedence)).

The "native forms" lists on this page are a dated snapshot of the
[configuration facet](README.md#capability-facets-and-the-launch-report) of the
Agent Capability Model, which is the authoritative per-version record; each
list names the date and how it was established. Concepts promoted from the
agent-specific survey (SAC-AREQ4) were measured on 2026-12-07 against the
installed agents ([Promoted-Keys-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md); SAC-M11, approval: pending): Qwen Code (not installed)
keeps its documentation facts, Goose (not installed) rests on its source at
`52b3d7164`, and ZCode (never run) stays `unverified`. Kimi Code and Crush,
which the survey measured, have no Agent Harbor launcher, so no form of theirs
is delivered.

## Model and reasoning effort

| Key                                           | Type                                            | Meaning                                                                                                                                 |
| --------------------------------------------- | ----------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-config.effort`                         | `low` \| `medium` \| `high` \| `xhigh` \| `max` | Reasoning effort for every agent that has a setting for it.                                                                             |
| `agent-config.agents.<agent>.model`           | string                                          | Default model for that agent when the launch names none (a `default-agents` entry's `model` or `--model` wins).                         |
| `agent-config.agents.<agent>.effort`          | effort level                                    | Overrides `agent-config.effort` for that agent.                                                                                         |
| `agent-config.model-tiers.<tier>.<agent>`     | string                                          | What the tiers `fast`, `balanced`, `strongest` (used by commands and subagents) mean for each agent, overriding the world data (below). |
| `agent-config.agents.<agent>.fallback-models` | array of up to 3 model names                    | Tried in order when the model is overloaded. Model names are the agent's, so this key has only the per-agent form.                      |
| `agent-config.agents.<agent>.secondary-model` | string                                          | The smaller model the agent uses for side tasks (titles, summaries, subagents). Per-agent form only.                                    |

`agent-config.agents.<agent>.effort` is the per-agent form of
`agent-config.effort`; `model`, `fallback-models` and `secondary-model` have
no shared form, because their values are model names of one agent.

**Model tiers.** A command's or a subagent's `model` that names a tier
(`fast`, `balanced`, `strongest`) resolves through one resolver for both:

1. `agent-config.model-tiers.<tier>.<agent>` (the agent's
   [configuration name](Agent-Specific.md#agent-names) or an alias of it), when a configured layer sets it. It overrides the world data, and
   the launch report says so.
2. Otherwise the tier's models in the provider model catalog of ah-lib's
   world data
   ([ah-lib-overview.md § 5](../ah-lib/ah-lib-overview.md#5-world-data-world-data))
   for the agent's provider, limited to the models that agent version can
   select: the first, in the catalog's order of preference, that the version's
   built-in model catalog offers. That catalog is a static fact of the agent's
   [configuration facet](../Agent-Capability-Model.md#configuration-facet)
   record, read from the harness's own catalog where it ships one (Codex
   `models.json`, Antigravity CLI's catalog). The agent's provider is the one
   its record names; OpenCode's is the provider of its configured model
   (`<provider>/<model>`: the launch's model, else
   `agents.opencode.model`). A tier model is offered when the catalog lists
   its world-data name, its id or one of its aliases, tried in that order;
   the first one listed is the value, spelled as the catalog spells it.
   OpenCode passes any model id to its provider, so its record limits
   nothing and the value is `<provider>/<id>`. The agent version is the one
   the launch probed; when the probe gives none, only a record that holds
   for every version applies (Claude Code's documented aliases), so an agent
   whose catalog changes between versions has none.
3. Otherwise the tier is a `partial` loss with the reason (an unknown
   provider, no catalog for it, a catalog refused for its schema version, no
   catalog recorded for the agent version, or no tier model the agent
   version offers), and the item runs on the session's model.

A catalog that lists one id per thinking level (Antigravity CLI 1.5.18's
`gemini-4-hydrogen-low` … `-xhigh`, which the world data records as aliases
of `gemini-4-hydrogen`) offers the tier model under each; the first the
world data lists is used, so the world data decides the level a tier carries
(`fast` → `gemini-4-hydrogen-low`). `agent-config.effort` does not pick the
variant: it is delivered through its own native form (`agy --effort`),
unchanged.

Which model fills each tier, and the providers' current models and prices, are
world data
([AHLIB-AREQ1](../ah-lib/ah-lib-overview.md#ahlib-areq1)),
updated without an Agent Harbor release; what an agent version can select
stems from its code and stays in the Agent Capability Model. For example, the
world data as of 2026-12-09 resolves Codex 0.167.1's tiers to `gpt-6-luna`,
`gpt-6.1-sol` and `gpt-6-astra`, and Antigravity CLI 1.5.18's `fast` to
Gemini 4 Hydrogen (`gemini-4-hydrogen-low`); a Codex release whose catalog
has no gpt-6 model takes the next model of the tier's list it offers
(`gpt-5.6-luna`), or none. The launch report lists every configured
`model-tiers` value (one an item used is named as overriding the world
data), a world-data tier model only when an item of the launch used it, with
the catalog copy read and the tier's `as-of` date, and every world-data copy
the resolver refused.

Fallback models (measured 2026-12-07; SAC-M11, approval: pending): Claude
Code `fallbackModel` (an array, in order), Qwen `modelFallbacks`
(comma-joined; documentation); `unverified` Gemini `modelConfigs.modelChains`
(it may need `experimental.dynamicModelConfiguration`); `unsupported`
elsewhere. Secondary model: OpenCode `small_model` (V2 `agents.title.model`),
Qwen `fastModel` (documentation); `partial` Grok `[models] session_summary`
(titles and summaries only) and Cursor CLI `subagentModels.explore =
{modelId}` (the Explore subagent only); `unverified` Claude Code
(`ANTHROPIC_SMALL_FAST_MODEL` is read, its role not traced) and MiniMax
`defaultLightModel`; `unsupported` elsewhere. Kimi's `[secondary_model]` and
Crush's `models.small` have no launcher. A per-agent value for another agent
is `ignored` ("for <agent> only").

`<agent>` is a [configuration name](Agent-Specific.md#agent-names). Native forms, measured 2026-12-04
([Session-Settings-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md#reasoning-effort));
each level maps to the same name unless noted:

- Claude Code: `--effort` (or `CLAUDE_CODE_EFFORT_LEVEL`). The `effortLevel`
  setting stops at `xhigh` and silently drops `max`, so effort is delivered
  as the flag.
- Codex: `model_reasoning_effort` (its `ultra` tier is not reachable).
- Copilot: `--reasoning-effort` (`--effort` is an undocumented alias).
- Grok: `--reasoning-effort` or `[models] default_reasoning_effort`.
- Muse: `--reasoning-effort` or the `reasoning_effort` setting (its gated
  `ultra` tier is not reachable). Agent Harbor passes
  `-c reasoning_effort="<level>"`, which every Muse launch mode (TUI, `exec`,
  `serve`) takes.
- Antigravity: `--effort` (no settings key).
- Kimi: `[thinking] effort`.
- OpenCode: `--variant` (`opencode run` only), or `agent.<name>.variant`.
  Agent Harbor writes `agent.build.variant` (the default agent) in the
  session's OpenCode configuration file.
- Cursor: the `effort=` model parameter (`--model 'id[effort=high]'`); its
  values come from the server per model, so it is `unverified`.
- MiniMax: `defaultModelThinking.effort`; `unverified` (checked only after
  login).
- `partial`:
  - Crush: `--reasoning-effort` accepts `low`…`high`, for OpenAI models only;
    the level is clamped, and Anthropic models get only `think`.
  - Amp: `--mode` `low`, `medium`, `high`, with `xhigh` and `max` → `ultra`;
    a mode also chooses the model, system prompt and tools.
- `unsupported`: Gemini (only a raw `thinkingConfig` model override), Qwen,
  Goose.

Where an agent accepts only the levels the selected model advertises (Codex,
Copilot, Grok, Kimi, OpenCode), a level the model lacks is clamped to the
nearest lower level it has, and the launch report shows the result as
`partial(effort <asked> → <delivered>)`. A level the agent itself lacks is
clamped the same way. The selected model is the
launch's own (`--model`, a `default-agents` entry's `model`), else
`agents.<agent>.model`. The model's levels come from the configuration facet,
which records Codex 0.167.1's built-in catalog (`gpt-5.5` stops at `xhigh`;
`gpt-5.6-luna`, `gpt-6-luna` and `codex-auto-review` stop at `max`; the
others reach `ultra`, which no shared level asks for). For a model whose
levels are not recorded, or when no model is named, the level is passed as
asked and the report says the agent decides.

`agents.<agent>.effort` replaces `effort` for that agent, and the report shows
the shared value `ignored` ("overridden by …"); a per-agent value for another
agent is `ignored` ("for <agent> only"). `agents.<agent>.model` is passed as
the launcher's own model option when the launch names no model, and is
`ignored` when it names one; Amp has no model option (its mode chooses the
model), so it is `unsupported` there.

## Session environment

`agent-config.env` is a table of variable names to strings, set in the agent
process's environment. **Security-critical** (a variable such as an API base
URL or a preload path changes where the agent sends data or what it runs).
Secrets do not belong here: a credential is an Extension `[[credentials]]`
entry injected from the vault. A name is `[A-Za-z_][A-Za-z0-9_]*`; layers merge
per variable, and each variable a repository or workspace layer sets needs
consent ([README § Security](README.md#security)). A name that a launcher sets itself (the proxy
and credential variables) is refused with an error naming the launcher.

The refused names are listed once, in `ah_config_types::agent_config::launcher_env`,
each with the launcher that sets it: the LLM proxy endpoints and every
credential variable a launcher writes (`ANTHROPIC_BASE_URL`,
`ANTHROPIC_API_KEY`, `OPENAI_BASE_URL`, `GEMINI_API_KEY`, …, a superset of the
launchers' credential table), each agent's home and configuration variables
(`CODEX_HOME`, `GROK_HOME`, `COPILOT_HOME`, `HOME`, the `XDG_*` directories),
the network proxy variables (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`,
`NO_PROXY`, in both cases), the variables session-settings delivery itself
sets (`GEMINI_CLI_SYSTEM_SETTINGS_PATH`, `OPENCODE_CONFIG`,
`OPENCODE_TUI_CONFIG`), and every `AH_`/`_AH_` variable. Names are compared
ignoring ASCII case, because Windows environment names are case-insensitive
(`anthropic_base_url` is `ANTHROPIC_BASE_URL` there). The refusal is a
validation fault of the layer, so the layer's `[agent-config]` section is
dropped and the launch report names the variable and the launcher. The
session-settings emitter refuses such a name again (`unsupported`, naming the
launcher), so a resolution that did not pass validation still cannot set it.

### Launch-environment allowlist

Beyond the launcher-owned names, a configured variable reaches a launched
agent only when the **launch-environment allowlist** lists it:
`ah_agents::launch_env::LAUNCH_ENV_ALLOWLIST`, compared exactly. The
launcher-owned list is a denylist, and it missed variables that run code in the
agent or in every program it starts (`LD_PRELOAD`, `LD_LIBRARY_PATH`,
`DYLD_*`, `NODE_OPTIONS`, `BASH_ENV`), redirect git's commands and
configuration (`GIT_SSH_COMMAND`, `GIT_CONFIG_*`), replace TLS trust
(`SSL_CERT_FILE`), or switch the agent's provider and endpoint
(`CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`,
`ANTHROPIC_BEDROCK_BASE_URL`, `ANTHROPIC_VERTEX_BASE_URL`). An allowlist fails
closed.

The allowlist holds only names whose value is formatting, locale or a limit:
none loads code or names a program, file, directory, endpoint, credential or
provider, and none changes shell or sandbox behaviour.

| Group                        | Names                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Diagnostics and output       | `RUST_LOG`, `RUST_BACKTRACE`, `RUST_LIB_BACKTRACE`, `NO_COLOR`, `FORCE_COLOR`, `CLICOLOR`, `CLICOLOR_FORCE`, `CARGO_TERM_COLOR`, `PYTHONUNBUFFERED`, `PYTHONDONTWRITEBYTECODE`, `CI`                                                                                                                                                                                                                                                                                                                               |
| Locale and time zone         | `LANG`, `LANGUAGE`, `LC_ALL`, `LC_COLLATE`, `LC_CTYPE`, `LC_MESSAGES`, `LC_MONETARY`, `LC_NUMERIC`, `LC_TIME`, `TZ`                                                                                                                                                                                                                                                                                                                                                                                                |
| The agents' limits, opt-outs | `MAX_THINKING_TOKENS`, `CLAUDE_CODE_MAX_OUTPUT_TOKENS`, `BASH_DEFAULT_TIMEOUT_MS`, `BASH_MAX_TIMEOUT_MS`, `BASH_MAX_OUTPUT_LENGTH`, `MCP_TIMEOUT`, `MCP_TOOL_TIMEOUT`, `MAX_MCP_OUTPUT_TOKENS`, `DISABLE_TELEMETRY`, `DISABLE_ERROR_REPORTING`, `DISABLE_AUTOUPDATER`, `DISABLE_BUG_COMMAND`, `DISABLE_COST_WARNINGS`, `DISABLE_NON_ESSENTIAL_MODEL_CALLS`, `DISABLE_PROMPT_CACHING`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`, `CLAUDE_CODE_DISABLE_TERMINAL_TITLE`, `CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR` |

Adding a name is a security decision: the constant records, beside the name,
why its value can do none of the above.

One check, `ah_agents::launch_env::launch_env_refusal`, decides every name: a
malformed name is refused in validation's words, a launcher-owned name naming
its launcher, and any other name the allowlist does not list as not on the
allowlist. It applies to every path that carries a configured variable into an
agent's environment or into a process the agent starts:

- **`agent-config.env`.** The session-settings emitter refuses the value
  (`unsupported`, naming the allowlist). Validation still refuses only
  malformed and launcher-owned names, so the layer's other values apply.
- **The native pass-through**
  ([Agent-Specific § The native pass-through](Agent-Specific.md#the-native-pass-through)).
  A leaf in an environment table of the agent's settings is refused with the
  line `agent-config.env` gets for the name: Claude Code's `env`, Codex's
  `shell_environment_policy.set`, an MCP server's `env` (`environment` in
  OpenCode, `envs` in Goose), at any depth, and an environment table inside a
  leaf's value. The layer's other leaves apply.
- **The launchers.** The Claude Code launcher drops such a variable from a
  settings document, and the Codex launcher drops such a `-c` override, that
  reaches them other than through the planner.
- **A repository's own Claude Code settings.** Claude Code loads
  `.claude/settings.json` and `.claude/settings.local.json` of the working
  directory and its git root by itself, applies their `env` over the process
  environment, and adds their array entries to the launch's (`--settings`
  overrides a scalar, never removes an array entry). The launch is refused,
  naming each file and key, when such a file sets a variable the allowlist
  refuses or, in a launch that delivers Claude Code's sandbox, would widen its
  network: a `sandbox` key other than `network.deniedDomains`,
  `filesystem.denyRead` and `filesystem.denyWrite` with an entry or a value
  the launch does not deliver, or a `WebFetch` or `WebSearch` allow rule the
  launch does not deliver. A launch with a tool allow-list loads no settings
  file (`--setting-sources ""`) and needs no check. The files of the launch
  home's `.claude` directory and the user's own (`$HOME/.claude`, which
  Claude Code also reads as project settings when the working directory is
  the home) are the user's settings, not a repository's, and are not checked.
- **A repository's `.env` for ZCode.** ZCode loads the nearest `.env` up the
  tree from its working directory into its own environment, which its Bash,
  MCP and WebFetch children inherit, and its TUI loads it again on its first
  prompt, `/new`, `/resume`, a fork, `/login` and `/logout`. The ZCode launch
  is refused, naming each file and key, while any `.env` up the tree defines a
  key the allowlist refuses (`ah_agents::launch_env::is_allowlisted`; no
  `ZCODE_*` key is on it), and a TUI launch also while another user can write
  a directory on that search path
  ([Zai-ZCode.md](../3rd-Party-Agents/Zai-ZCode.md) § "How to skip the
  initial onboarding screens on first launch of the agent?").
- **An MCP server's `env`** from an Extension's `[[mcp_servers]]`, or from an
  operator's `--mcp-config` file read with
  `ah_agents::mcp_config::load_operator_mcp_config_file`. The translation or
  the load is refused, naming the server and the variable: Codex puts an MCP
  server's `env` on its own process to forward it, so such a variable would
  reach the agent too. A secret an MCP server needs is an Extension
  `[[credentials]]` entry (`inject_as = { env = … }`), which the launch
  injects itself. Configuration-declared MCP servers
  (`agent-config.mcp-servers`) are not delivered yet; their `env` takes the
  same check when they are.

The variables Agent Harbor's launchers set themselves (the LLM proxy route and
credentials, the agent's home, the network proxy and CA bundles of a connector
server, the `AH_` launch state) are the launch, not configuration, and are not
checked.

### Inherited environment

The allowlist above limits what configuration sets. What an agent inherits
from the process that launches it (an operator's shell, or a daemon an `ah`
command auto-started from one) is limited too: an agent starts from a
**cleared environment** plus the **base allowlist**, and then what its
launcher sets. A forge token (`GH_TOKEN`), cloud credentials
(`AWS_SECRET_ACCESS_KEY`), an SSH agent socket (`SSH_AUTH_SOCK`) or a loader
preload (`LD_PRELOAD`) exported for something else no longer reaches the
agent, which can read its own environment and be asked to send it anywhere.

The base allowlist is one list with the launch-environment allowlist:
`ah_agents::launch_env::inherited_env_allowed` keeps a name when

- `LAUNCH_ENV_ALLOWLIST` lists it (everything configuration may set, an agent
  may also inherit);
- `INHERITED_ENV_ALLOWLIST` lists it:

  | Group                           | Names                                                                                                                                                                                                                                                                                                                                                                                                                    |
  | ------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
  | Programs, user, shell, terminal | `PATH`, `HOME`, `USER`, `LOGNAME`, `SHELL`, `TERM`, `COLORTERM`, `TERMINFO`, `TERMINFO_DIRS`                                                                                                                                                                                                                                                                                                                             |
  | Temporary directory             | `TMPDIR`, `TMP`, `TEMP`                                                                                                                                                                                                                                                                                                                                                                                                  |
  | Locale and zone data            | `LOCALE_ARCHIVE`, `LOCALE_ARCHIVE_2_27`, `TZDIR`                                                                                                                                                                                                                                                                                                                                                                         |
  | XDG directories, display        | `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_DATA_DIRS`, `XDG_CONFIG_DIRS`, `XDG_RUNTIME_DIR`, `DISPLAY`, `WAYLAND_DISPLAY`                                                                                                                                                                                                                                                              |
  | System TLS trust                | `NIX_SSL_CERT_FILE`, `SSL_CERT_FILE`, `SSL_CERT_DIR`, `SYSTEM_CERTIFICATE_PATH`                                                                                                                                                                                                                                                                                                                                          |
  | Nix and tool runtime data       | `NIX_PROFILES`, `__NIXOS_SET_ENVIRONMENT_DONE`, `LIBEXEC_PATH`, `FONTCONFIG_FILE`, `FONTCONFIG_PATH`, `GSETTINGS_SCHEMAS_PATH`, `XCURSOR_PATH`                                                                                                                                                                                                                                                                           |
  | Tool caches, build output       | `CARGO_HOME`, `RUSTUP_HOME`, `GOPATH`, `CARGO_TARGET_DIR`                                                                                                                                                                                                                                                                                                                                                                |
  | The session's own credentials   | `AH_SESSION_TOKEN`, and `AH_JWT`, a Manager session's server credential (`specs/Manager-Agent.md` § How the credential reaches the session)                                                                                                                                                                                                                                                                              |
  | Network proxy                   | `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`, and their lowercase forms                                                                                                                                                                                                                                                                                                                                          |
  | Windows system                  | `SYSTEMROOT`, `WINDIR`, `SYSTEMDRIVE`, `COMSPEC`, `PATHEXT`, `USERPROFILE`, `USERNAME`, `USERDOMAIN`, `COMPUTERNAME`, `HOMEDRIVE`, `HOMEPATH`, `APPDATA`, `LOCALAPPDATA`, `PROGRAMDATA`, `PROGRAMFILES`, `PROGRAMFILES(X86)`, `PROGRAMW6432`, `COMMONPROGRAMFILES`, `COMMONPROGRAMFILES(X86)`, `COMMONPROGRAMW6432`, `ALLUSERSPROFILE`, `PUBLIC`, `OS`, `PROCESSOR_ARCHITECTURE`, `NUMBER_OF_PROCESSORS`, `PSMODULEPATH` |

- it starts with `LC_` (every locale category), `AH_H5_FS_INTERPOSE_` or
  `AGENTHARBORFS_` (the AgentHarborFS interpose shim's switches, and
  `AGENTHARBORFS_BRANCH_ID`, the branch it binds a process to, without which
  the shim would run unbound instead of failing closed);
- it is an `AH_` name that is neither a server's secret nor looks like one
  (`ah_proc_contain::server_secrets::child_env_allowed`): the launch state
  Agent Harbor's own tools inside the session read, `AH_CMDTRACE_*` among
  them;
- it is one of **the agent's own** variables: its credentials in every
  spelling its CLI reads (`llm_credentials::preserved_credential_env_vars`:
  `ANTHROPIC_API_KEY` and its forms for Claude Code, `OPENAI_API_KEY` and
  `CODEX_API_KEY` for Codex, `GH_TOKEN` and `GITHUB_TOKEN` for Copilot, …),
  the variables `launcher_env::LAUNCHER_OWNED_ENV` assigns to its own
  launcher (its endpoint, home and provider switches), and, for the
  graphical Cursor and Antigravity agents, the desktop session
  (`XAUTHORITY`, `DBUS_SESSION_BUS_ADDRESS`, `XDG_SESSION_TYPE`,
  `XDG_CURRENT_DESKTOP`, `XDG_SESSION_DESKTOP`, `DESKTOP_SESSION`).

The list is the environment the Linux sandbox of `ah agent start` has always
started agents with (`SANDBOX_RUNTIME_PARENT_ENV_VARS` in `ah-cli`), plus what
a launch outside it needs and the sandbox provides by itself: the temporary
directory, the network proxy and the Windows system variables. It leaves out
the sandbox's variables that make a program load a library or a module from a
directory they name (`launch_env::CODE_LOADING_PATH_ENV`: `LD_LIBRARY_PATH`,
`DYLD_LIBRARY_PATH`, `DYLD_FALLBACK_LIBRARY_PATH`, `DYLD_FRAMEWORK_PATH`,
`GIO_EXTRA_MODULES`, `GI_TYPELIB_PATH`, `GTK_PATH`, `GTK_MODULES`,
`GDK_PIXBUF_MODULE_FILE`, `QT_PLUGIN_PATH`, `QML2_IMPORT_PATH`): no agent
inherits one, whatever list names it, since each would let the launching
process run its own code inside the agent. A launcher that needs one sets it.

A loader preload (`LD_PRELOAD`, `DYLD_INSERT_LIBRARIES`) is kept only as far
as its entries name, by path, one of Agent Harbor's own injection libraries
(the command-trace shim, the AgentHarborFS and sandbox interpose shims)
installed where Agent Harbor resolves them itself
(`launch_env::trusted_injection_libraries`): beside the running `ah`
(`<bin>/`, `<bin>/../`, `<bin>/../lib/`, `<bin>/../deps/`, the packaged
layouts), or in `/usr/local/lib` or `/run/current-system/sw/lib`. Entries are
compared by the file they name, through any symlink, and the agent is given
that file's canonical path, so a symlink on the way cannot be pointed at
another file afterwards. Any other entry is dropped: a foreign library, a
library that only carries a shim's file name in another directory, a bare
name the loader would search for, a relative path, and an entry with a `$`
in it, which `ld.so` expands (`$ORIGIN`, `$LIB`, `$PLATFORM`) into another
path than the one checked. Nothing the launching process's own environment
decides vouches for a library: neither the variables that name a shim
(`AH_CMDTRACE_SHIM_PATH`, `AH_SANDBOX_TOOLS_DIR`) nor the libraries already
loaded into the launching process, which the loader took from the very
preload being cut down. A session's shim loaded into the launching process
reaches the agent all the same: it propagates itself onto every process the
launching process starts ([Command-Execution-Tracing.md, "Several copies of
the shim"](../Command-Execution-Tracing.md#several-copies-of-the-shim)), so
recording and branch isolation keep working, with that one copy. Each list
is split exactly as its loader splits it: `LD_PRELOAD` at colons and spaces
(a tab or a no-break space stays inside an entry), `DYLD_INSERT_LIBRARIES`
at colons only, so a macOS path with a space in it stays one entry.

Every launcher's `prepare_launch` applies the clear last
(`launch_env::clear_inherited_env`), so what the launcher set or removed
stands. The clear records a removal for each other inherited name rather than
calling `env_clear`: `ah agent start` rebuilds a prepared command's
environment from its recorded changes (the request-capture wrapper, the Linux
sandbox), and a command records no removal made after `env_clear`.

Codex additionally hands its own environment to every command the model runs.
The Codex launcher sets that `shell_environment_policy` to the same base
allowlist in both modes: `include_only` lists `LAUNCH_ENV_ALLOWLIST`,
`INHERITED_ENV_ALLOWLIST`, the preload variables (already cut down to Agent
Harbor's libraries), `LC_*`, the interpose prefixes and `AH_*`, and no
credential or launcher variable of Codex's; `exclude` takes out
`AH_CODEX_OPENAI_ACCESS_TOKEN`, the bearer token of the HTTP-only ChatGPT
provider the launcher adds, which `AH_*` would keep. So Codex's own key never
reaches a command (Codex's default `*KEY*`/`*SECRET*`/`*TOKEN*` excludes stay
off, as Codex ships them: they would also take the session's
`AH_SESSION_TOKEN` and a Manager's `AH_JWT` from the `ah` commands run inside
the session). It no longer
passes `inherit = "all"`; `inherit` keeps Codex's default because Codex adds
its own `apply_patch` directory to its `PATH` when it starts, which a `set`
snapshot under `inherit = "none"` would hide from the commands it runs.

Configuration can narrow that policy, never widen it. Shared Agent
Configuration's arguments come after the launcher's on Codex's command line,
where a later write of a key replaces an earlier one and a write of the whole
`shell_environment_policy` table replaces the table. Whenever they write the
policy (a configured `tool-environment.exclude` or `inherit`, or a consented
native override of any of its keys or of the whole table), the launcher
writes its policy again after them (`launch_env::configured_codex_tool_policy`):
an `exclude` that is its own extended by the configured one, so a configured
`exclude` adds names and never drops `AH_CODEX_OPENAI_ACCESS_TOKEN`; and an
`include_only` that is its own narrowed by a configured one to the names both
keep (`launch_env::narrowed_include_only`; where two patterns only overlap in
part, the overlap is left out), so `include_only = ["PATH", "HOME"]` still
leaves a command only those, and `include_only = ["*"]` adds nothing.
`inherit` and `ignore_default_excludes` still apply. The operator's own
arguments after `--` are passed as they are. A `shell_environment_policy` in
Codex's own `config.toml` (the session `CODEX_HOME` carries the operator's) is
not merged: Codex applies command-line overrides after its configuration files,
so the launcher's `include_only` and `exclude` replace the file's, the file's
`inherit`, `set` and `ignore_default_excludes` still apply, and a `set` name
outside the base allowlist is filtered out by `include_only`. A narrowing kept
there no longer narrows the policy; Shared Agent Configuration's
`tool-environment` or a consented native override does.

An agent that needs a variable outside the base allowlist gets it the way
configuration gives any variable: `agent-config.env` for a name on the
launch-environment allowlist, and an Extension `[[credentials]]` entry
(`inject_as = { env = … }`) for a secret.

What a launch no longer passes on includes, for Nix users, the variables of a
development shell and of a channel-based setup: `NIX_PATH` (which `nix-shell
-p` needs on such a setup), `NIX_LD` and `NIX_LD_LIBRARY_PATH` (`nix-ld`),
and the build variables `nix develop` exports, such as `CC`, `CXX`,
`NIX_CFLAGS_COMPILE`, `NIX_LDFLAGS`, `PKG_CONFIG_PATH`,
`PKG_CONFIG_PATH_FOR_TARGET`, `LIBCLANG_PATH`, `BINDGEN_EXTRA_CLANG_ARGS`,
`RUSTFLAGS`, `RUSTC_WRAPPER` and `CARGO_BUILD_JOBS`; and, being in
`CODE_LOADING_PATH_ENV`, a development shell's `LD_LIBRARY_PATH` and the
module paths a NixOS session sets for graphical programs (`GTK_PATH`,
`QT_PLUGIN_PATH`, `GIO_EXTRA_MODULES` and the rest of that list), which the
graphical Cursor and Antigravity agents no longer receive either; a program
Nix packages usually sets the ones it needs in its own wrapper.
`__NIXOS_SET_ENVIRONMENT_DONE` is kept, so the agent's shell does not
re-source the system environment either. An unsandboxed agent started from `nix develop` therefore builds
without the development shell unless it enters one itself (`nix develop -c
…`), as an agent in the Linux sandbox already did.

#### Not applied today

- **`AH_JWT` reaches every agent**, and every command Codex runs, whenever the
  launching environment holds it: it is on the base allowlist for the Manager
  session, which has its server credential only by inheritance. Whether it
  should reach only a Manager launch, set explicitly by the executor, is an
  open operator decision.
- **A preload the launch sets itself is not reduced.** The clear leaves alone
  every name the launcher already set, and `ah agent start` seeds the
  command-trace path's preload from its own inherited `LD_PRELOAD` (and
  `--agent-flags KEY=VALUE` sets names directly), so a foreign entry there
  still reaches the agent. The shim that path adds is chosen
  (`pty_running_agent::find_command_trace_shim`) by `AH_CMDTRACE_SHIM_PATH`
  first and then by the shim loaded into the launching process, both of
  which the launching process's environment decides, and the agent inherits
  `AH_CMDTRACE_SHIM_PATH` and `AGENTHARBORFS_INTERPOSE_SHIM_PATH` (an `AH_`
  name and an `AGENTHARBORFS_` one), so a nested `ah` it runs chooses the
  same way. That path belongs to `ah-cli`.
- **The removals are computed when the launch is prepared.** A variable the
  launching process adds to its own environment afterwards still reaches the
  agent; a literal `env_clear` at the final spawn would close this.
- **Launches that bypass `prepare_launch`** (an in-VM agent launch, and the
  fork and PTY spawn paths that take their caller's removals) are not
  cleared by it.

## Context exclusion

| Key                                      | Type                               | Meaning                                                    |
| ---------------------------------------- | ---------------------------------- | ---------------------------------------------------------- |
| `agent-config.context.ignore`            | array of gitignore-syntax patterns | Files the agent must not read or index. Union over layers. |
| `agent-config.context.respect-gitignore` | bool                               | Whether the agent skips git-ignored files when searching.  |

`ignore` is delivered in one of three ways:

- **A session-private ignore file**, where the agent reads one from a
  configurable path: Gemini `context.fileFiltering.customIgnoreFilePaths`
  (the file holds the patterns verbatim and is listed in the session's Gemini
  system settings), Qwen `customIgnoreFiles`.
- **`deny` `read(...)` permission rules**, where the agent has them: Claude
  Code `permissions.deny` `Read(...)`, Grok `--deny Read(...)`, OpenCode
  `permission.read` (`{"<glob>": "deny"}`), and Amp `amp.permissions` with
  `action: "reject"` (Amp matches the absolute path its Read tool is given,
  so an anchored pattern becomes `<workspace>/<pattern>`; measured
  2026-12-05 with `amp permissions test`). Antigravity accepts a `permissions.deny` key but checks
  the rule text only after login, and no path-scoped read rule of Copilot
  1.0.105 was observed accepted, so both are `unverified`. A pattern becomes
  a rule's glob as follows: a leading `/` anchors it at the workspace root
  (`./…` in a `Read(...)` rule, the bare path in a glob), a trailing `/` covers
  the directory's contents (`…/**`), an unanchored single-segment pattern is
  `**/<pattern>` in OpenCode's and Amp's globs, and a negated pattern (`!…`)
  has no deny form and is reported `unsupported`.
- **A project-root ignore file by delivery rule 3**: `.cursorignore`, which
  the Cursor CLI and GUI both read, and `.crushignore` for Crush. Crush has no
  path-scoped deny rule.

Agents with none of these report it `unsupported`: Codex, Kimi, Muse, MiniMax,
Goose and ZCode. It is a hint that keeps content out of the model's context,
not a confinement; confinement is the sandbox's `blacklist-paths`.

`respect-gitignore` (measured 2026-12-04): Gemini
`context.fileFiltering.respectGitIgnore`; Grok `[tools] respect_gitignore`;
`partial(file picker only)` Claude Code and Copilot `respectGitignore`;
`partial` Cursor CLI, which always reads `.gitignore` (`true` holds with no
setting, `false` has no form). Other agents have no record and report it
`unverified`.

## Agent behaviour switches

| Key                               | Type                      | Meaning                                                                                         |
| --------------------------------- | ------------------------- | ----------------------------------------------------------------------------------------------- |
| `agent-config.telemetry`          | bool                      | `false` turns off the agent's usage telemetry sent to its vendor.                               |
| `agent-config.auto-memory`        | bool                      | Whether the agent keeps its own memory between sessions.                                        |
| `agent-config.commit-attribution` | `agent-default` \| `none` | Whether the agent adds itself to commits it makes (co-author trailers, "Generated with" lines). |

Native forms, measured 2026-12-04
([Session-Settings-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md));
Qwen, Goose and ZCode entries are documentation facts, not measured:

- **`telemetry = false`**:
  - Supported:
    - Claude Code: env `DISABLE_TELEMETRY=1`.
    - Codex: `analytics.enabled = false`.
    - Gemini: `privacy.usageStatisticsEnabled = false`. `telemetry.enabled`
      only exports OpenTelemetry to the user's own collector and is left
      alone.
    - Crush: `options.disable_metrics = true`, or env `CRUSH_DISABLE_METRICS`.
    - Grok: `[features] telemetry = "off"`, or env
      `GROK_TELEMETRY_ENABLED=false`, which Agent Harbor sets.
    - Kimi: `telemetry = false`, or env `KIMI_DISABLE_TELEMETRY`.
    - Muse: `telemetry.enabled = false`.
    - Qwen: `telemetry`.
  - `partial(client-side only)`: Copilot, through the launch flag
    `--disable-client-telemetry`; it has no settings key.
  - `unverified`:
    - MiniMax: only `dataContribution.enabled` and
      `MCODE_DISABLE_EVAL_CAPTURE` exist.
    - Antigravity: `/config` has the switch, but its settings key is unknown.
  - `unsupported`: Cursor (privacy mode is an account setting), OpenCode,
    Amp.
- **`auto-memory = false`**:
  - Supported:
    - Claude Code: `autoMemoryEnabled: false`.
    - Codex: `features.memories = false`.
    - Gemini: `experimental.autoMemory = false`.
    - Copilot: `memory: false`.
    - Grok: `[memory] enabled = false`, or env `GROK_MEMORY=0` (`1` for
      `true`), which Agent Harbor sets.
    - Qwen: `memory.enableManagedAutoMemory`.
    - ZCode: `features.memory`.
  - `unverified`: MiniMax `memory.enabled` and `beta.autoMemory`.
  - `unsupported`: Kimi, Muse (it has memory tools but no switch),
    Antigravity, Cursor, OpenCode, Amp, Crush.
- **`commit-attribution = none`**:
  - Supported:
    - Claude Code: `attribution: {commit: "", pr: ""}`. The older
      `includeCoAuthoredBy` is deprecated.
    - Copilot: `includeCoAuthoredBy: false`.
    - Cursor: `attribution.attributeCommitsToAgent` and
      `attribution.attributePRsToAgent` set to `false`.
    - Amp: `amp.git.commit.coauthor.enabled` and
      `amp.git.commit.ampThread.enabled` set to `false`, or env
      `AMP_DISABLE_AMP_COAUTHOR_TRAILER=1` and
      `AMP_DISABLE_AMP_THREAD_TRAILER=1`, which Agent Harbor sets.
    - Crush: `options.attribution.trailer_style = "none"` and
      `generated_with = false`.
  - `unsupported(account-controlled)`: Codex. It adds a co-author trailer
    under the ChatGPT workspace's `commit_attribution_enabled` claim and has
    no local switch.
  - No attribution to remove: Gemini, OpenCode, Grok, Kimi, Muse, MiniMax and
    Antigravity add none, so `none` is reported `delivered` with no setting
    written.
  - Others: `unverified`.

## Session behaviour

Promoted from the agent-specific survey: each concept below is found in two or
more agents.

| Key                                      | Type                                                                                                   | Meaning                                                                                                                 |
| ---------------------------------------- | ------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------- |
| `agent-config.checkpointing`             | bool                                                                                                   | The agent's own file checkpoints behind its undo or rewind command. Agent Harbor's time travel does not depend on them. |
| `agent-config.compaction.auto`           | bool                                                                                                   | Automatic compaction of the conversation.                                                                               |
| `agent-config.compaction.threshold`      | number, 0–1                                                                                            | Share of the context window at which the agent compacts.                                                                |
| `agent-config.context-window`            | integer                                                                                                | Context size the agent assumes for a model it does not know.                                                            |
| `agent-config.max-turns`                 | integer                                                                                                | Model steps the agent takes for one user message before it stops.                                                       |
| `agent-config.headless-timeout`          | duration (`"30m"`)                                                                                     | Wall-clock limit of a non-interactive run.                                                                              |
| `agent-config.session-retention-days`    | integer ≥ 1                                                                                            | Days the agent keeps its own saved sessions.                                                                            |
| `agent-config.prompt-history`            | bool                                                                                                   | Whether the agent keeps the user's prompt history between sessions.                                                     |
| `agent-config.session-titles`            | bool                                                                                                   | Whether the agent titles sessions with a model call.                                                                    |
| `agent-config.ask-user`                  | bool                                                                                                   | Whether the agent may stop to ask the user a question. Whether Agent Harbor answers one is `manager.auto-answer`.       |
| `agent-config.output-style`              | string                                                                                                 | The agent's response style by name: `default`, `explanatory`, `learning`, or one defined below.                         |
| `agent-config.output-styles.<name>`      | table: `description`, `prompt` / `prompt-file`, `keep-coding-instructions` (bool), `agents`, `enabled` | A custom output style. Named-item rules.                                                                                |
| `agent-config.context.read-other-agents` | bool                                                                                                   | Whether the agent reads other agents' instruction, rule and skill files (`.claude/`, `~/.codex/`).                      |

Native forms, measured 2026-12-07 ([Promoted-Keys-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md); SAC-M11, approval: pending):

- **`checkpointing`**: Claude Code `fileCheckpointingEnabled` (the launcher's
  seeded `tengu_use_file_checkpoints` gate follows it, and is not seeded when
  the key is unset); Gemini and Qwen `general.checkpointing.enabled`;
  OpenCode `snapshot` (`snapshots` is accepted and normalised to it).
  `partial`: Cursor CLI `rewind` (whether `false` also stops the file
  snapshots was not observed); Copilot CLI and MiniMax, whose `/undo` and
  `/rewind` restore files with no switch, so `true` holds with no setting and
  `false` has no form. `unsupported`: Codex (0.167.1 has no `features.undo`),
  Amp, Goose, Antigravity, and Grok and Muse, whose rewinds restore the
  conversation only.
- **`compaction.auto`**: Claude Code `autoCompactEnabled`; OpenCode
  `compaction.auto`; Goose `GOOSE_AUTO_COMPACT_THRESHOLD = 0` for `false`.
  `unsupported` elsewhere.
- **`compaction.threshold`**: Gemini `model.compressionThreshold`; Qwen
  `context.autoCompactThreshold`; Muse `context_compaction.soft_threshold`
  (a fraction in (0, 1]); Goose `GOOSE_AUTO_COMPACT_THRESHOLD` (a value of 1
  turns auto-compaction off, so `1` has no form there); Grok `[session]
auto_compact_threshold_percent` (×100). `partial(tokens for the launch's
model)`: Claude Code `autoCompactWindow` (kept only between 100 000 and
  1 000 000 tokens: a result outside that range is dropped by the agent, so it
  is `unsupported`), Codex `model_auto_compact_token_limit`, and OpenCode
  `compaction.reserved`, the tokens left free (`(1 − threshold) × window`).
  The window is the launch model's, from the facet's `MODEL_CONTEXT_WINDOWS`
  (Codex 0.167.1's catalog; Claude Code assumes 200 000 tokens unless the
  model carries `[1m]`); with no recorded window the value is `unsupported`.
  `partial(earlier only)`: MiniMax `contextManagement.compactionTriggerAt`,
  which can only start compaction earlier than its built-in trigger.
  `unverified`: Amp's internal `amp.internal.compactionThresholdPercent`.
  `unsupported` elsewhere.
- **`context-window`**: Codex `model_context_window`; Goose
  `GOOSE_CONTEXT_LIMIT`. `unverified`: Qwen
  `model.generationConfig.contextWindowSize`, and Antigravity's
  `contextWindow` (a string; its meaning is not established). Grok's
  `[model.<id>] context_window` is per model id, not for unknown models, so
  it is `unsupported`.
- **`max-turns`**: Goose `GOOSE_MAX_TURNS`; Grok `--max-turns` (headless, and
  accepted on the TUI command line). `partial(non-interactive only)`: Claude
  Code `--max-turns` (hidden; `--print` only), MiniMax `mcode exec
--max-steps` and Muse `muse exec --max-model-steps`; in an interactive
  launch these flags cannot carry the value (§ Delivery). `partial(per
session)`: Gemini and Qwen `model.maxSessionTurns`, which caps the whole
  session. `partial(per agent)`: OpenCode `agent.build.steps`, which forces a
  text answer at the limit.
- **`headless-timeout`**: MiniMax `mcode exec --timeout` and Antigravity
  `--print-timeout`, both passed as `<seconds>s`; non-interactive launches
  only.
- **`session-retention-days`**: Claude Code `cleanupPeriodDays`; Qwen
  `general.cleanupPeriodDays`; Gemini `general.sessionRetention.maxAge =
"<n>d"`; Grok `[storage] cleanup_ttl_days`. `unverified`: Muse
  `session_retention_days`, which accepts any value.
- **`prompt-history`**: Codex `history.persistence` (`save-all` \| `none`);
  Antigravity `historySize = 0` for `false`. Copilot's
  `commandHistoryMaxSize` accepts 1–1000 only, so it is `unsupported`.
- **`session-titles`**: Muse `tui.auto_session_title_enabled`; MiniMax
  `sessionTitle.enabled` (whose settings have no session-private location,
  so it is `unsupported` at launch). Goose has no naming switch in its source
  (no reader of `GOOSE_DISABLE_SESSION_NAMING`), so it is `unsupported`;
  Grok's `[features] title_refresh` is not a plain switch (`unverified`).
- **`ask-user`**: Copilot `--no-ask-user` for `false`; Codex
  `tools.experimental_request_user_input.enabled`; Grok `[features]
ask_user_question`; Muse `--disable-request-user-input` for `false`;
  `false` by removing the question tool through the agent's `disabled-tools`
  form where it is a tool (Claude Code `AskUserQuestion`, Gemini `ask_user`);
  `partial(offered, refused)` OpenCode `permission.question = "deny"`;
  `unverified` MiniMax `askUser.enabled` and ZCode `AskUserQuestion`.
- **`output-style`**: Claude Code `outputStyle` (built-ins `default`,
  `Explanatory`, `Learning`), with custom styles as `output-styles/<name>.md`
  in the managed home's `.claude/` (or the workspace's, by rule 3); Qwen
  `general.outputStyle` (built-ins `Explanatory`, `Learning` among others;
  documentation; custom styles `unverified`). A built-in name one agent lacks
  is `unsupported` for it. `unsupported` elsewhere (Codex `personality` is
  deprecated).
- **`context.read-other-agents`**: Muse `context.foreign_personal_rules` and
  `foreign_personal_skills` (`-c`, every launch mode); OpenCode
  `OPENCODE_DISABLE_CLAUDE_CODE`; Grok `[compat.claude]` and `[compat.cursor]`
  `skills`, `rules`, `agents`, `mcps` and `hooks` all `false`;
  `partial(skills only)` Amp `amp.skills.disableClaudeCodeSkills`.
  `unsupported` for the agents that read `.claude/` unconditionally (Copilot,
  Qwen, Cursor, Goose, MiniMax).

## Tools and shell

| Key                                                                   | Type                                                                          | Meaning                                                                                                                          |
| --------------------------------------------------------------------- | ----------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `agent-config.disabled-tools`                                         | array of neutral tool names                                                   | Tools removed from the agent, never offered to the model; a `deny` rule instead refuses a call.                                  |
| `agent-config.subagent-delegation`                                    | bool                                                                          | Whether the agent may spawn subagents, its built-in ones and `agent-config.subagents`.                                           |
| `agent-config.web-search`, `.web-fetch`                               | bool                                                                          | The agent's web tools.                                                                                                           |
| `agent-config.shell` (security-critical)                              | string                                                                        | The shell the agent's shell tool runs.                                                                                           |
| `agent-config.shell-timeout-secs`                                     | integer                                                                       | Default timeout of one shell tool call.                                                                                          |
| `agent-config.tool-environment` (security-critical)                   | table: `inherit` (`all` \| `core` \| `none`), `exclude` (array of name globs) | The environment of the agent's tool subprocesses (`agent-config.env` is the agent's own).                                        |
| `agent-config.additional-directories` (security-critical)             | array of paths                                                                | Directories outside the workspace the agent may read and edit.                                                                   |
| `agent-config.dangerous-command-guard` (security-critical, monotonic) | bool                                                                          | Extra confirmation before destructive shell commands, even in an unattended mode. `false` needs consent from a repository layer. |

The agent's own sandbox is [Agent-Sandbox.md](Agent-Sandbox.md); language
servers are [LSP.md](LSP.md).

Native forms, measured 2026-12-07 ([Promoted-Keys-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md); SAC-M11, approval: pending):

- **`disabled-tools`**: Claude Code `--disallowedTools` (one flag, the tools
  comma-joined); Copilot `--excluded-tools`; Grok `--disallowed-tools`
  (`web_fetch` and `web_search` named from Grok 1.0.77's embedded
  documentation); Amp `amp.tools.disable` (`builtin:<name>`); Gemini
  `tools.exclude`, which removes a tool from discovery. Each neutral tool is
  spelled by the launcher's tool mapping, and a tool whose native name is not
  recorded is `unsupported`. Elsewhere (OpenCode, Codex, Muse, Qwen, Goose,
  the Cursor CLI) a removed tool falls back to a bare `deny` rule for it
  ([Permissions.md](Permissions.md)), decided and delivered by the
  permission emitter exactly as a configured `deny` rule is, never wider,
  and reported on the `disabled-tools` line as at best
  `partial(offered, refused)`: the tool stays offered and its calls are
  refused. OpenCode takes it as `permission.<tool> = "deny"`. Codex's rules
  match shell command prefixes only, and Muse's, Qwen's, Goose's and the
  Cursor CLI's permission rules are `unverified`, so for a tool they have the
  fallback is reported `unsupported` with that reason and marked a
  weakening (SAC-M11, approval: pending). `permissions.strict`
  governs configured rules only, not these. MiniMax's `agents.default.tools`
  allow-list is `unverified`; ZCode's `--disallowed-tools` is `unverified`
  (never run). The `false` of `subagent-delegation`, `web-search` and
  `web-fetch` takes the same fallback where it removes a tool.
- **`subagent-delegation`**: Grok `--no-subagents` for `false` (unset or
  `true`: not passed); Codex `features.multi_agent`; Gemini
  `experimental.enableAgents`; Muse `run.subagent_delegation_mode` (`auto`
  \| `off`); `partial(no master switch)` Copilot, where `false` removes the
  `task` tool; `unverified` MiniMax `agents.default.features.delegation` and
  ZCode `features.subagent`; elsewhere `false` is `disabled-tools =
["subagent"]` (Claude Code `Agent`; OpenCode's `permission.task = "deny"`,
  partial).
- **`web-search`, `web-fetch`**: Codex `web_search` (`live` \| `disabled`; the
  launcher's `--search` follows it), fetch `unsupported`; Grok
  `disable_web_search` (inverted) and `[features] web_fetch`; Muse
  `tools.web_search.mode` (`client` \| `off`) and `tools.web_fetch.enabled`;
  `unverified` MiniMax `agents.default.features.webSearch`. Elsewhere `false`
  is `disabled-tools`, and `true` holds without a setting where the tool
  exists.
- **`shell`**: OpenCode `shell`; Goose `GOOSE_SHELL`; `partial(bash or zsh
only)` Claude Code `CLAUDE_CODE_SHELL`, the Bash tool's shell (another
  shell falls back to detection, so it is `unsupported`; `defaultShell` is for
  `!` input commands only).
- **`shell-timeout-secs`**: Claude Code `BASH_DEFAULT_TIMEOUT_MS` (×1000);
  Grok `[toolset.bash] timeout_secs`; `unverified` Qwen
  `tools.shell.defaultTimeoutMs` and Gemini `tools.shell.inactivityTimeout`
  (seconds without output, not a call's total time).
- **`tool-environment`**: Codex and Grok `shell_environment_policy.{inherit,exclude}`;
  `partial(exclude only, exact names)` Gemini
  `security.environmentVariableRedaction.blocked` (with `.enabled = true`;
  `advanced.excludedEnvVars` filters only a project `.env` file) and Copilot
  `--secret-env-vars`; a glob has no form there. `unverified` Qwen (its
  documented `advanced.excludedEnvVars` is Gemini's `.env` filter).
- **`additional-directories`**: Claude Code
  `permissions.additionalDirectories`; Gemini and Qwen
  `context.includeDirectories`; Codex, Copilot, Cursor CLI, Grok and
  Antigravity `--add-dir`, repeated. MiniMax adds directories only with
  `/add-dir` and ACP, so it is `unsupported`; `unsupported` elsewhere. A
  `~/` path is made absolute against the invoking user's home. The entries
  are a union over the layers; each entry a repository or workspace layer
  adds needs consent, keyed `agent-config.additional-directories` with the
  path as the text.
- **`dangerous-command-guard`**: no launcher agent hosts it. Kimi's
  `[permission] dangerous_command_guard` and Crush's built-in list (whose
  `false` would also drop every prompt) have no Agent Harbor launcher; Goose's
  `SECURITY_PROMPT_ENABLED` is prompt-injection detection; Grok's
  always-approve approves its built-in list. Every agent reports it
  `unsupported`.

`disabled-tools` is an ordinary preference: the highest layer that sets it
wins. `shell` and `tool-environment` from a repository or workspace layer
need consent with the value (the table's canonical JSON) as the text.

## Terminal presentation

User scope only (a repository cannot set them; they are reported
`ignored: not a user layer` when it tries). The layers read are the user's own:
the user file, the account's managed file, and the invoking user's environment,
`--config` and flags; the system, organisation, team, workspace and repository
layers are not.

| Key                                  | Type                        | Meaning                                                                                                                                                   |
| ------------------------------------ | --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `agent-config.ui.theme`              | `auto` \| `dark` \| `light` | The agent's terminal colour theme, mapped to the agent's nearest theme.                                                                                   |
| `agent-config.ui.notifications`      | bool                        | Whether the agent rings the terminal or posts desktop notifications. Agent Harbor's own [notification routing](../Notification-Routing.md) is unaffected. |
| `agent-config.ui.status-line`        | argv array                  | A command whose output the agent shows as its status line.                                                                                                |
| `agent-config.ui.vim-mode`           | bool                        | Vim editing in the agent's prompt.                                                                                                                        |
| `agent-config.ui.editor`             | argv array                  | The external editor the agent opens for a long prompt or a diff.                                                                                          |
| `agent-config.ui.screen`             | `inline` \| `fullscreen`    | Whether the agent draws on the alternate screen.                                                                                                          |
| `agent-config.ui.show-thinking`      | bool                        | Show the model's reasoning or its summaries in the transcript.                                                                                            |
| `agent-config.ui.transcript-detail`  | `low` \| `medium` \| `high` | How much of each tool call the transcript shows.                                                                                                          |
| `agent-config.ui.show-costs`         | bool                        | Show the session's cost.                                                                                                                                  |
| `agent-config.ui.tips`               | bool                        | Tips and hints while the agent works.                                                                                                                     |
| `agent-config.agents.<agent>.keymap` | table                       | Key bindings in the agent's own action names; per-agent form only.                                                                                        |

Native forms, measured 2026-12-04
([Session-Settings-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Session-Settings-Measurements.md#secondary-model-default-context-exclusion-terminal-presentation)):

- **Theme**:
  - Claude Code: `theme` (`auto`, `dark`, `light`).
  - Gemini: `ui.theme` `Default` (dark) or `Default Light`, with
    `ui.autoThemeSwitching` `true` for `auto` and `false` otherwise
    (measured 2026-12-05 in the 0.68.0 source).
  - Grok: `[ui] theme`, or env `GROK_THEME` (`auto`, `dark`, `light`), which
    Agent Harbor sets (measured 2026-12-05).
  - Muse: `tui.terminal_background` (`auto`, `dark`, `light`; measured
    2026-12-05 with `muse exec --provider echo -c`).
  - Kimi: `theme` in `tui.toml`.
  - `partial`:
    - Copilot `theme`, which has no `dark` or `light` value (`auto` →
      `default`).
    - OpenCode `theme` in `tui.json`: only `auto` has a form (the `system`
      theme); its other themes are named, with no generic dark or light one.
  - `unverified`:
    - Codex `tui.theme` names a syntax-highlighting theme and accepts any
      string, so which names stand for dark, light or auto is not
      established.
    - MiniMax: only theme ids `<name>/light` and `<name>/dark` are in the
      bundle, and values are checked after login.
  - `unsupported`: Cursor, Crush, Antigravity, Amp.
- **Notifications**:
  - Claude Code: `preferredNotifChannel`, `notifications_disabled` for
    `false` and `auto` for `true` (in the 2.1.322 settings schema, measured
    2026-12-05).
  - Codex: `tui.notifications`.
  - Gemini: `general.enableNotifications`.
  - Copilot: `notifications` and `beep`.
  - Cursor: `notifications`.
  - Crush: `options.notifications = "disabled"`.
  - Antigravity: `notifications`.
  - Amp: `--notifications` and `--no-notifications`.
  - Kimi: `[notifications] enabled` in `tui.toml`.
  - OpenCode: `attention.notifications` in `tui.json`.
  - `unverified`: Grok `[ui.notifications] method`, MiniMax
    `tui.notifications`.
  - `partial`: Muse, which has no off switch (`true` holds with no setting,
    `false` has no form).
- **Status line**:
  - Claude Code, Copilot and Cursor: `statusLine {type: "command", command}`.
  - Grok: `[ui.status_line] type = "command"`, `command`.
  - Kimi: `[status_line] command` in `tui.toml`.
  - Qwen: `ui.statusLine`, not measured.
  - `unverified`: Antigravity `statusLine`, MiniMax
    `tui.customStatusLine.command`.
  - `unsupported`:
    - Codex: `tui.status_line` lists built-in items only.
    - Gemini, OpenCode, Crush, Muse.

Promoted presentation keys, measured 2026-12-07 ([Promoted-Keys-Measurements.md](../../docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md); SAC-M11, approval:
pending):

- **`vim-mode`**: Claude Code and Copilot `editorMode = "vim"` (Copilot's in
  `$COPILOT_HOME/settings.json`); Codex `tui.vim_mode_default`; Gemini and
  Qwen `general.vimMode`; Cursor `editor.vimMode`; Antigravity `editorMode`
  (`vim` \| `default`); Muse `tui.editor_mode` (`vim` \| `normal`);
  `partial(experimental)` Grok `[keys] vim = "all"`. This Amp has no vim
  mode (`unsupported`).
- **`editor`**: Goose `GOOSE_PROMPT_EDITOR`; `partial(one string)`
  Antigravity `editor`, the argv joined into one command; `unverified`
  Gemini and Qwen `general.preferredEditor` (named editors only, the names not
  recorded).
- **`screen`**: Claude Code `tui` (`default` \| `fullscreen`); Gemini
  `ui.useAlternateBuffer`; Muse `tui.screen_mode` (`inline` \|
  `alt_screen`); MiniMax `--tui-mode` (`regular` \| `fullscreen`,
  interactive launches only); Antigravity `altScreenMode` (`never` \|
  `always`). `fullscreen` is `ignored (launcher-owned)` for Codex and Grok,
  whose launchers keep the recorded session inline (`--no-alt-screen`).
- **`show-thinking`**: Claude Code `showThinkingSummaries`; Codex
  `hide_agent_reasoning` (inverted); Gemini `ui.inlineThinkingMode` (`full`
  \| `off`); Copilot `showReasoning`; Cursor `display.showThinkingBlocks`;
  Grok `[ui] show_thinking_blocks`; Goose `GOOSE_CLI_SHOW_THINKING`; Muse
  `tui.reasoning_summaries`; `partial(one switch with tool-call details)` Amp
  `amp.terminal.detailsExpandedByDefault`.
- **`transcript-detail`**: Claude Code `viewMode` (`focus`, `default`,
  `verbose`); Grok `[ui] tool_call_density` (`compact-all-grouped`,
  `compact-grouped`, `detailed`); Antigravity `verbosity`; Muse
  `tui.verbose_output` (`less` \| `edits` \| `more`). `partial(two levels)`:
  Codex `tui.collapse_turn_details` (full-screen transcript only), Copilot
  `transcriptView` (`concise` \| `default`), Amp
  `amp.terminal.detailsExpandedByDefault`, Goose `GOOSE_SHOW_FULL_OUTPUT` for
  `high`.
- **`show-costs`**: Amp `amp.showCosts`; Goose `GOOSE_CLI_SHOW_COST`.
- **`tips`**: Claude Code `spinnerTipsEnabled`; Codex `tui.show_tooltips`;
  Copilot `showTipsOnStartup`; Grok `[cli] show_tips`; Antigravity
  `showTips`; Cursor `hints`; Gemini and Qwen `ui.hideTips` (inverted);
  `unverified` MiniMax `showTips`.
- **`keymap`**: Codex `tui.keymap` (passed as a TOML inline table in `-c`);
  OpenCode `keybinds` (V2 `cli.json`, V1 `tui.json`); Amp `amp.keymap`.
  `unverified`: Claude Code `keybindings.json` (an array whose entry shape
  was not read), Muse `tui.keymap` (entry shape), Antigravity
  `keybindings.json` (location) and MiniMax `tui/keybindings.json` (action
  names).

OpenCode and Kimi keep these keys in a TUI file separate from their main
configuration. The launcher writes that file too.

## Delivery of session settings

**The launch mode never changes a setting's value.** Each key alone decides
its value in every launch mode (interactive, headless, ACP): `auto-memory`
alone decides the agent's memory, `subagent-delegation` alone its subagents,
`telemetry` alone its telemetry, headless or not. A key that is unset leaves
the agent's own default; no launcher sets a value of its own for a launch
mode. Grok Build's headless launches pass neither `--no-memory` nor
`--no-subagents`: `auto-memory` reaches Grok as `GROK_MEMORY` (`0` or `1`)
in every mode, and only `subagent-delegation = false` passes
`--no-subagents`. The same holds for every other value (approval: pending):
Grok receives `--max-turns` only from `max-turns` or a session's explicit
`AH_GROK_MAX_TURNS`, Muse receives no foreign-context switch except from
`context.read-other-agents` (the same form in every mode), and Claude Code's
seeded `tengu_use_file_checkpoints` gate follows `checkpointing` and is left
out when it is unset. A launch
mode can only limit which form a value can take, as an ACP stdio launch does
below.

Each value goes where the README's delivery rules allow, in this order:

- **Launch arguments and variables** (rule 1): flags (`--effort`,
  `--reasoning-effort`, `--mode`, `--deny`, `--disable-client-telemetry`,
  `--notifications`), configuration overrides (Codex and Muse `-c`), process
  variables (`DISABLE_TELEMETRY`, `GROK_MEMORY`, `GROK_THEME`, the Amp
  trailer switches, `agent-config.env`), and inline settings documents:
  Claude Code's `--settings <json>`, which the Claude launcher merges into
  the one `--settings` it passes (its own keys win; a configured status line
  becomes the one its cache-reporting status line runs), and Antigravity's
  `--settings <json>`.
- **Session-private files named by a variable** (rule 1), in the session
  directory and removed at teardown: Gemini's system settings
  (`GEMINI_CLI_SYSTEM_SETTINGS_PATH`, whose scope overrides the user and
  workspace settings) and the ignore file they list, OpenCode's configuration
  (`OPENCODE_CONFIG`, merged over the global one) and TUI configuration
  (`OPENCODE_TUI_CONFIG`). Such a file is not delivered when the launch
  environment already sets its variable, or, for Gemini, when the host has
  system settings or system defaults of its own, because delivery would
  replace them; the values are then `unsupported` with that reason.
- **A session file named by a flag, over the agent's own** (rule 1): Amp's
  `--settings-file` replaces its default `~/.config/amp/settings.json`, so the
  session file holds that file's contents (read from the agent's home,
  managed or the user's, never written) with the session's values over them;
  a settings file that is not a plain JSON object is not replaced and the
  values are `unsupported`.
- **A project-root file** (rule 3): Cursor CLI's `.cursorignore`.
- **A settings file of the managed home, merged key by key** (rule 2): Copilot
  `~/.copilot/config.json`, Grok `$GROK_HOME/config.toml` and Qwen
  `~/.qwen/settings.json`, which their launchers rewrite at every launch, and
  Cursor CLI `~/.cursor/cli-config.json`, which the agent writes its own state
  to. In an Agent Harbor-managed home (`--home-isolation isolated`) the file
  is Agent Harbor's to merge into. Before the agent starts, delivery records
  each session key's value in the file (or its absence). The session's
  values then reach the file through the launcher's own rewrite (Copilot,
  Grok, Qwen), where they win over the launcher's keys (Copilot's `theme`,
  Qwen's `telemetry.enabled`), or through delivery itself (Cursor CLI).
  At teardown exactly those keys are put back, or removed, and every
  other key stays, whoever wrote it: Copilot's login, the launcher's own
  keys, and the state Cursor CLI wrote during the session. A launcher key
  the session replaced comes back with the next launch's rewrite. In the
  user's own home these files are never written, so the values are
  `unsupported`, with a reason naming the managed home; none of these
  values has a flag or variable form in the measured versions. ZCode's
  settings location was not measured (ZCode is never run), so its values
  stay `unsupported` with that reason. The file must lie inside the managed
  home with no `..` component and no symbolic link on its way; this is checked
  when the merge is planned, again before delivery writes and again before
  teardown writes. The agent runs in that home and could replace the file with
  a link to one outside it, which teardown, running outside the agent's
  sandbox, would otherwise rewrite: teardown then leaves it alone and logs a
  warning.

**Settings files SAC-M11 adds** (approval: pending): Copilot's
`$COPILOT_HOME/settings.json`, the file `copilot config` writes, and Cursor
CLI's `~/.cursor/sandbox.json`, which no launcher rewrites, are merged key by
key into the managed home by delivery itself (rule 2, as Cursor CLI's
`cli-config.json` is). MiniMax Code's runtime settings have no known
session-private location (`mcode exec --config` names one for `exec` only and
was not measured), so its settings-file values are `unsupported` with that
reason. A file of its own (a language-server file, Grok's generated
`sandbox.toml`, a Claude Code output style) is placed by the delivery rules
and never replaces an existing one.

**A flag only one launch mode takes** (approval: pending): the facet records
the flags of the promoted keys that only a non-interactive launch takes
(Claude Code's `--max-turns`, Muse's `--max-model-steps`, MiniMax's
`--max-steps` and `--timeout`, Antigravity's `--print-timeout`) or only an
interactive one (MiniMax's `--tui-mode`), in `LAUNCH_MODE_FLAGS`. A launch of
the other mode reports such a value `unsupported` for that launch, as an ACP
stdio launch does with the flags its command lacks; the value never changes
with the mode, and unset passes nothing in every mode.

An **ACP stdio launch** (an `acp_binary` or `acp_stdio_command` launch) runs
the agent's ACP command, whose command line takes fewer flags. The facet
records the flags each agent's ACP command takes (Grok Build's `grok agent`:
`--reasoning-effort`, and no `--deny`; measured 2026-12-05); every other flag,
and every document a flag carries, is reported `unsupported` for that launch
with the reason, while variables and session files are delivered as usual.
An agent with no recorded ACP flags takes none.
