<!-- cspell:words goosehints gooseignore -->

# Goose — Integration Notes

> Usually this information can be obtained by checking out command-line help screens or man pages for the agent software.

## Overview

Goose is an AI-powered coding assistant CLI tool developed by Block. It provides an interactive coding experience with support for various AI providers and extensions.

- **Website**: <https://block.github.io/goose/>
- **Documentation**: <https://block.github.io/goose/docs/>
- **GitHub**: <https://github.com/block/goose>
- **Version**: 1.6.0 (as of this writing)

### Task start-up command

Goose can be started with a specific task prompt in several ways:

1. **Direct text input**:

   ```bash
   goose run -t "Implement a user authentication system"
   ```

2. **From a file**:

   ```bash
   goose run -i instructions.txt
   ```

3. **Interactive session**:

   ```bash
   goose session
   ```

4. **With custom system instructions**:
   ```bash
   goose run --system "You are a senior Ruby developer" -t "Refactor this legacy code"
   ```

### Checkpointing (point-in-time restore of chat + filesystem)

No official checkpointing mechanism was found in Goose docs that restores both chat and filesystem to a specific moment in time. Documentation emphasizes sessions and recipes/extensions; file‑system snapshots or rollbacks are not documented as a built‑in feature.

- Scope: No documented file snapshots. Checkpointing not supported as defined by AH.
- Restore semantics: N/A. Use external VCS or your own tooling for file rollback.

### Session continuation (conversation resume)

Goose documents sessions that primarily track conversation and basic context. These enable resuming work but are distinct from filesystem checkpoints.

- **Session creation**: Sessions may be created automatically when running commands
- **Resume capability**: `goose session --resume` to continue the most recent session
- **Resume by id**: `goose session --resume --session-id <id>` continues that
  session; `--session-id` requires `--resume`, and `goose run` takes the same
  pair (`crates/goose-cli/src/cli.rs` in the goose source). The id is the
  session's row id in `sessions.db`. This is the recipe of Goose's entry in the
  recovery capability registry (`crates/ah-recovery-capability`), where the
  `ah goose` launcher supplies `session` or `run` itself.
- **Named sessions**: `--name <NAME>` to create/resume identifiable sessions
- **Path-based sessions**: `--path <PATH>` to scope session location
- **Export/list/remove**: `goose session export|list|remove`

### Where are chat sessions stored?

- Location (typical): `~/.local/share/goose/sessions/`
- Format: Internal Goose representation; export to Markdown supported
- Persistence: Sessions persist across Goose restarts

### What is the format of the persistent chat sessions?

- Internal format not specified in help; export produces Markdown. Trimming sessions manually is not documented; use built‑in export if needed.

### How is the use of MCP servers configured?

Goose supports MCP servers through both built-in and external configurations:

**Command-line options:**

- `--with-builtin <NAME>`: Add one or more builtin extensions that are bundled with goose
- `--with-extension <COMMAND>`: Add stdio extensions from full commands with environment variables
- `--with-remote-extension <URL>`: Add remote extensions from a URL
- `--with-streamable-http-extension <URL>`: Add streamable HTTP extensions from a URL

**Built-in MCP servers:**

- `goose mcp <NAME>`: Run one of the MCP servers bundled with goose

**Configuration files:**

- `~/.config/goose/config.yaml`: Main configuration file for MCP server settings

**Environment variables:**

- No specific MCP-related environment variables documented

### Support for custom hooks

**Status: lifecycle hooks through Open Plugins** (Goose v1.61.1, the latest
release). Source: <https://github.com/aaif-goose/goose/tree/main/documentation/docs/guides> (published at <https://goose-docs.ai>), checked 2026-12-04.

- **Files:** a plugin's `hooks/hooks.json`, under `~/.agents/plugins/<plugin>/`
  (user) or `.agents/plugins/<plugin>/` (project). `${PLUGIN_ROOT}` expands
  to the plugin directory.
- **Shape (Claude-style):** `{"hooks":{"<Event>":[{"matcher":"<regex>","hooks":[{"type":"command","command":"…","timeout":…,"on_failure":…}]}]}}`.
  A bare `"*"` matcher is invalid, and Goose skips that hook without an
  error; omit the matcher to match every tool.
- **Events (12):** `SessionStart`, `SessionEnd`, `Stop`, `UserPromptSubmit`,
  `PreToolUse`, `PreToolUseResult`, `PostToolUse`, `PostToolUseFailure`,
  `BeforeReadFile`, `AfterFileEdit`, `BeforeShellExecution`,
  `AfterShellExecution`.
- **Blocking:** exit status 2, or `{"decision":"block","reason":"…"}` on stdout.

Agent Harbor does not install Goose hooks yet; its Time Travel integration
for Goose observes the session externally.

### Recipes, slash commands, instructions and skills

Source: <https://github.com/aaif-goose/goose/tree/main/documentation/docs/guides> (published at <https://goose-docs.ai>), checked 2026-12-04.

- **Recipes** are Goose's prompt templates: `.goose/recipes/` (project),
  `~/.config/goose/recipes/` (global), `GOOSE_RECIPE_PATH`,
  `GOOSE_RECIPE_GITHUB_REPO`. A recipe (YAML or JSON) has `version`, `title`,
  `description`, `instructions`, `prompt`, `parameters[]`, `extensions`,
  `settings`, `sub_recipes`, `response.json_schema` and `retry`; `{{ param }}`
  is Jinja. `goose run --recipe <file> --params key=value` runs one.
- **Recipes as slash commands:** `slash_commands: [{command, recipe_path}]`
  in `config.yaml` makes `/<command>` run a recipe. A slash command passes
  exactly one parameter, so the recipe's other parameters need defaults.
- **Instruction files:** `CONTEXT_FILE_NAMES` (a JSON array, default
  `["AGENTS.md",".goosehints"]`) names the files read at every level from the
  git root down; `~/.config/goose/.goosehints` is global. `@file` inlines a
  file. `.gooseignore` is no longer documented; the hint loader honours
  `.gitignore` only.
- **Skills:** `~/.agents/skills/`, `.agents/skills/`, plugin skills, and for
  backward compatibility `.goose/skills/`, `.claude/skills/`,
  `~/.claude/skills/`. Agent Harbor has no Goose skill writer yet
  (`supports_skills()` is `false`), so the Extensions translator's Goose skill
  facet is **unverified**: the agent can host skills, Agent Harbor does not
  deliver them yet.
- **Permissions:** `GOOSE_MODE: auto|approve|smart_approve` (default `auto`);
  per-tool rules in `~/.config/goose/permission.yaml`.

### Credentials

Goose stores credentials and configuration in the following precise locations:

**Configuration files:**

- **Main config file**: `~/.config/goose/config.yaml` - Contains provider settings, API keys, and authentication details
- **Sessions directory**: `~/.local/share/goose/sessions` - Stores session data and conversation history
- **Logs directory**: `~/.local/state/goose/logs` - Contains log files

**Environment variables:**

- Various `GOOSE_*` environment variables for provider configuration (exact variables depend on configured providers)

**Provider-specific storage:**

- API keys are stored in the main config file (`~/.config/goose/config.yaml`) for different AI providers (OpenAI, Anthropic, etc.)
- Provider-specific authentication tokens and credentials are managed within the config file structure

**What Goose 1.50.1 actually reads** (source at tag `v1.50.1`): the provider and model from
`GOOSE_PROVIDER` / `GOOSE_MODEL` (environment first, then `config.yaml`); each provider's key
from its environment variable first, then Goose's secret store, which is one JSON object in
the OS keyring (service `goose`, user `secrets`) or `secrets.yaml` when `GOOSE_DISABLE_KEYRING`
is set; the key variables are `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GOOGLE_API_KEY`,
`XAI_API_KEY`, `OPENROUTER_API_KEY` (the `GOOSE_*_API_KEY` spellings are not read), and each
provider's host from `<PROVIDER>_HOST`. The OAuth providers keep their tokens in
`~/.config/goose/<provider>/tokens.json` (`chatgpt_codex`, `xai_oauth`, `gemini_oauth`) or, for
`github_copilot`, a GitHub token in the secret store and the exchanged Copilot token in
`githubcopilot/info.json`.

**Remote LLM proxy.** A Goose account is one API-key provider's key stored with its provider
(`ah credentials add goose` / `import goose`); the proxy presents it on that provider's host
only, and the device's Goose runs that provider with the placeholder key, the keyring off and
the proxy's CA in `GOOSE_CA_CERT_PATH`
([Remote-LLM-Proxy-Goose-Qwen-Copilot.md](../Remote-LLM-Proxy-Goose-Qwen-Copilot.md), decision
Q53). Its `chatgpt_codex` and `xai_oauth` logins are held on the proxy host as Codex and grok
logins, and the device's Goose runs on a placeholder `tokens.json` (decision Q57); its
`gemini_oauth` and `github_copilot` providers are not served yet.

### Credential switching

Cross-agent design, methods M1-M6 and the decision rules: [Credential-Switching.md](Credential-Switching.md) (ACS-AREQ1); protocol and record format: [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md).

**Native login rewritten:** `~/.config/goose/chatgpt_codex/tokens.json` (the `chatgpt_codex` provider's ChatGPT login, `crates/goose/src/providers/chatgpt_codex.rs`); first-run state `config.yaml` `GOOSE_PROVIDER: chatgpt_codex`, as `goose configure` writes it. **Routing:** `HTTPS_PROXY` + `SSL_CERT_FILE`. **Sessions:** `goose run --no-session -t` and `goose session` (its usage-data question declined).

Measured with `just probe-agent-credential-switch-versions` (every pinned version) and `just probe-agent-credential-switch-methods` (the default version and the versions installed on the measuring host); records in `agent-credential-switching/goose.jsonl`. Cells: the account the retries carried (`B` = the new login; "kept A (n retries)" = every retry carried the old one), or for _next turn_ the account of the session's next turn after the switch; "turn failed" when the agent gave up the turn; in parentheses what else the run showed (a refresh grant, a revocation). Faults are the agent's retryable status, `401`, and none (next turn).

| Versions        | native-file, 503   | native-file, 401       | native-file, next turn |
| --------------- | ------------------ | ---------------------- | ---------------------- |
| 1.46.0 – 1.52.0 | B on the 1st retry | no retry (turn failed) | B                      |

Measured 2026-10-26.

**What the runs show:**

- Goose loads `tokens.json` for every request (`TokenCache::load` in `get_valid_token`), so the retry of a `503` and the next turn carry the new account.
- A `401` fails the turn.
- Its API-key providers keep their keys in the OS keyring or `secrets.yaml`, cached in memory (`secrets_cache`); they were not measured.

**Selected strategy:** Every measured version: **M1** (rewrite `tokens.json`, answer `503`).

**Needs a real test account:** The ChatGPT sign-in of `goose configure`.

### Agent Harbor Output Options Mapping

Goose has limited output format support - primarily text-based.

| AH Option                     | Values      | Goose Option              | Notes                                       |
| ----------------------------- | ----------- | ------------------------- | ------------------------------------------- |
| `--output-format=text`        | text        | (default)                 | Full TUI with live updates                  |
| `--output-format=basic-text`  | basic-text  | Not supported             | Fallback to text                            |
| `--output-format=json`        | json        | Not supported             | Fallback to text                            |
| `--output-format=stream-json` | stream-json | Not supported             | Fallback to text                            |
| `--non-interactive`           | -           | `run -t` / `--no-session` | Non-interactive mode, exits after execution |

**Non-Interactive Mode:**

Goose supports non-interactive execution via the `run` subcommand:

```bash
goose run -t "Generate unit tests for this function"
goose run -i instructions.txt
goose run --no-session -t "One-off task"
```

In this mode, Goose:

- Executes the prompt and prints the response to stdout
- Exits after completing the task (no follow-up prompts)
- Suitable for scripting, CI/CD pipelines, and automation
- Can use `GOOSE_MODE=auto` environment variable for fully autonomous execution

**Environment Variables:**

- `GOOSE_MODE=auto`: Enable fully autonomous execution without user confirmation

**Supported Combinations:**

| Agent TUI Style | Output Format | Output Flavor | Supported | Goose Args          | Fallback     |
| --------------- | ------------- | ------------- | --------- | ------------------- | ------------ |
| animated        | text          | native        | ✓         | `session` (default) | -            |
| basic           | text          | native        | ✗         | -                   | animated     |
| non-interactive | text          | native        | ✓         | `run -t "prompt"`   | -            |
| animated        | json          | native        | ✗         | -                   | text         |
| basic           | json          | native        | ✗         | -                   | text         |
| non-interactive | json          | native        | ✗         | -                   | text         |
| animated        | stream-json   | native        | ✗         | -                   | text         |
| basic           | stream-json   | native        | ✗         | -                   | text         |
| non-interactive | stream-json   | native        | ✗         | -                   | text         |
| \*              | \*            | ah            | ~         | Normalized by AH    | text parsing |

Notes:

- Goose does not have native JSON output support
- Non-interactive mode via `run -t` or `run --no-session`
- Session files are stored in JSONL format but this is for internal use
- Output flavor `ah` requires Agent Harbor to parse text output
- Use `--strict-output-spec` to fail instead of falling back to text
- For machine-readable output, consider using the ACP bridge (`goose acp`)

### Model Selection

Goose supports multiple AI providers and models:

**Supported Providers:**

- Anthropic (Claude models)
- OpenAI (GPT models)
- Amazon Bedrock
- Google (Gemini)
- Databricks
- Ollama (local models)

**Available Models (examples):**

- `gemini-2.5-pro`, `gemini-2.0-flash`, `gemini-2.0-flash-lite`
- `gpt-5` (Recommended), `gpt-5-mini`, `gpt-5-nano`, `gpt-4.1`
- Claude models (via Anthropic provider)
- Local models via Ollama

**Selection Methods:**

1. **Interactive `goose configure`**: Guided setup to select provider and model
2. **Configuration file**: `~/.config/goose/config.yaml` names the provider
   with `active_provider` and configures each one under `providers:`.
3. **Environment variables and legacy keys**: the older flat
   `GOOSE_PROVIDER` / `GOOSE_MODEL` keys and environment variables still
   override `active_provider`; `GOOSE_TEMPERATURE`, `GOOSE_MAX_TOKENS`.

Source: <https://github.com/aaif-goose/goose/tree/main/documentation/docs/guides> (published at <https://goose-docs.ai>), checked 2026-12-04. The provider and model the installed
1.50.1 reads are described in [Credentials](#credentials).

**Multi-Model Configuration:**

Goose supports using different models for different purposes:

```bash
export GOOSE_PROVIDER=openai
export GOOSE_MODEL=gpt-5
export GOOSE_PLANNER_PROVIDER=anthropic
export GOOSE_PLANNER_MODEL=claude-sonnet
```

**Agent Harbor Integration:**

```bash
# List available models for Goose
ah agent models --agent goose

# Start with specific model
ah agent start --agent goose --model gpt-5
```

### Known Issues

- **Provider compatibility**: Some features may vary depending on the chosen AI provider
- **Extension stability**: Custom extensions may have varying levels of stability
- **Resource usage**: Sessions and extensions can consume significant system resources
- **Network dependency**: Requires internet access for AI provider communication
- **No JSON output**: JSON output format not supported (text only)
- **No basic TUI**: No non-animated output mode available

## Findings — Session File Experiments (2025-09-10)

- Tooling: `docs/research/Tools/SessionFileExperiments/goose.py` executes a short `goose session` flow (pexpect‑only).
- Storage (observed): `~/.local/share/goose/sessions/` with files named by timestamp, e.g. `20250625_135230.jsonl`, `20250625_141115.jsonl`.
- Format (observed): JSONL. Header line includes `{ working_dir, description, message_count, total_tokens, ... }`. Subsequent lines alternate `role: "user"|"assistant"` entries; tool use is encoded as `content` parts with `type: "toolRequest"`/`"toolResponse"`, including `developer__shell` and `developer__text_editor` calls. Timestamps are epoch seconds in a `created` field.
- Resume: After producing a short session, `goose session --resume` continues the last session. No built‑in filesystem checkpointing observed.

Trim test (this machine):

- Source: `~/.local/share/goose/sessions/20250625_141115.jsonl` (169 lines)
- Backup: `.bak-YYYYMMDD-HHMMSS`
- Output: `.trimmed` (84 lines)
