# Cursor CLI — Integration Notes

## Overview

Cursor CLI (binary name: `cursor-agent`) is Cursor's AI-powered command-line interface that brings AI coding assistance directly to the terminal.

Cursor is now **Grok Build** (renamed 2026-11-30). `cursor.com/docs/*`
redirects (308) to `docs.grok.com/build/...`, the IDE is now the "Agents
Window", and the vendor documentation calls `cursor-agent` the **legacy CLI**.
Its configuration paths stay `.cursor/` and `~/.cursor/`. The new terminal
client `grok` (`~/.grok/config.toml`) is a separate agent, described in
[Grok-Build.md](Grok-Build.md). Checked 2026-12-04 against
<https://docs.grok.com/build/agents-window/customize-cursor> and the local
`cursor-agent` 2026.11.10-731fb78.

- **Website**: <https://cursor.com/cli>
- **Documentation**: <https://docs.grok.com/build/agents-window/customize-cursor> (the former <https://cursor.com/docs/cli/installation> redirects there)
- **GitHub**: Not publicly available (proprietary)
- **nixpkgs**: Available as `cursor-cli` in nixpkgs-unstable
- **Version tested**: 2025.09.18-39624ef (verified installed version)
- **Short description**: AI-driven terminal coding agent with multi-agent support, MCP integration, and CI/CD capabilities

### Task start-up commands

Cursor CLI can be started with a specific task prompt in several ways:

1. **Direct prompt**:

   ```bash
   cursor-agent "implement user authentication"
   ```

2. **Interactive session**:

   ```bash
   cursor-agent
   ```

3. **Non-interactive/print mode** (for automation):

   ```bash
   cursor-agent --print "find bugs and fix them"
   ```

4. **Resume specific chat**:

   ```bash
   cursor-agent --resume <chatId>
   ```

5. **Resume latest chat**:

   ```bash
   cursor-agent resume
   ```

6. **List available chats**:

   ```bash
   cursor-agent ls
   ```

7. **Model selection**:

   ```bash
   cursor-agent --model 'claude-opus-4-8[context=1m,effort=high,fast=false]' "implement feature X"
   cursor-agent --list-models
   ```

   A model ID takes bracketed parameters (`context`, `effort`, `fast`); the
   account's current list comes from `cursor-agent models` or
   `--list-models` (local `cursor-agent --help`, 2026.11.10-731fb78, checked
   2026-12-04).

**Interactive vs non-interactive**:

- Default: Interactive TUI mode
- `--print` flag: Non-interactive mode for scripts and automation
- Supports both `cursor-agent [prompt]` for quick tasks and `cursor-agent` alone for interactive sessions

**Machine-readable output**:

- `--output-format text | json | stream-json` (default: stream-json)
- Works only with `--print` mode
- Enables CI/CD integration and scripting

**Session resumption**:

- `--resume [chatId]`: Resume specific chat
- `cursor-agent resume`: Resume latest session
- `cursor-agent ls`: List available chats
- `cursor-agent create-chat`: Create new empty chat

**Model specification**:

- `--model <model>`: a model ID from `cursor-agent models`, optionally with
  bracketed parameters, e.g. `'id[context=1m,effort=high,fast=false]'`
- `--mode plan|ask` (`--plan` is `--mode=plan`): read-only planning or Q&A
- `--sandbox enabled|disabled`, `--auto-review` (a server-side classifier
  runs safe tool calls and asks about the rest), `-f`/`--yolo`,
  `--approve-mcps`, `--trust`
- `-w`/`--worktree [name]` starts in a git worktree under
  `~/.cursor/worktrees/<repo>/<name>`, running the setup scripts of
  `.cursor/worktrees.json` unless `--skip-worktree-setup`
- `--plugin-dir <path>` loads a local plugin; `cursor-agent plugin` manages
  plugins and marketplaces
- Can be changed within interactive session via UI

Source: local `cursor-agent --help`, 2026.11.10-731fb78, checked 2026-12-04.

### Support for custom hooks

**Status: lifecycle hooks in `hooks.json`, read by the legacy CLI.**

Source: <https://docs.grok.com/build/agents-window/hooks>, checked 2026-12-04.

- **Files and precedence:** enterprise (`/Library/Application Support/Cursor/hooks.json`,
  `/etc/cursor/hooks.json`) > team > project `.cursor/hooks.json` > user
  `~/.cursor/hooks.json` > plugins. The legacy CLI reads `~/.cursor/hooks.json`.
  Claude Code hooks are loaded too.
- **Shape:** `{"version":1,"hooks":{"<event>":[{"command":"…","type":"command"|"prompt","timeout":…,"matcher":"<regex>","failClosed":…,"loop_limit":…}]}}`.
- **Events (camelCase):** `sessionStart`, `sessionEnd`, `preToolUse`,
  `postToolUse`, `postToolUseFailure`, `subagentStart`, `subagentStop`,
  `beforeShellExecution`, `afterShellExecution`, `beforeMCPExecution`,
  `afterMCPExecution`, `beforeReadFile`, `afterFileEdit`,
  `beforeSubmitPrompt`, `preCompact`, `stop`, `afterAgentResponse`,
  `afterAgentThought`, `beforeTabFileRead`, `afterTabFileEdit`,
  `workspaceOpen`.
- **Decisions:** JSON on stdout with `permission: allow|deny|ask`,
  `updated_input`, `followup_message`. Exit status 2 denies; any other
  failure lets the call through unless the hook sets `failClosed`. Across
  sources, deny beats ask beats allow.

Agent Harbor's Time Travel integration for Cursor CLI does not use these
hooks yet; it monitors the filesystem and parses `stream-json` output.

### How to skip the initial onboarding screens on first launch of the agent?

Cursor CLI provides several authentication methods:

1. **Environment variable**:

   ```bash
   export CURSOR_API_KEY=your-api-key
   cursor-agent --print "task description"
   ```

2. **Command-line flag**:

   ```bash
   cursor-agent --api-key your-key "task description"
   ```

3. **Pre-authenticate via login command**:

   ```bash
   cursor-agent login
   # Then use cursor-agent normally
   ```

4. **Check authentication status**:
   ```bash
   cursor-agent status
   ```

For automated/non-interactive use, set `CURSOR_API_KEY` environment variable or use `--api-key` flag.

### Checkpointing (point-in-time restore of chat + filesystem)

**Status: NO built-in checkpointing found**

- **Official checkpointing**: Not documented
- **Scope**: N/A
- **Restore semantics**: N/A
- **Operational notes**: Use external version control for filesystem state

### Session continuation (conversation resume)

Cursor CLI supports session management:

- **Resume capability**: `cursor-agent sessions` lists available sessions; documentation indicates sessions can be resumed
- **Persistence**: Sessions are tracked and can be listed
- **Limitations**: Exact resumption command and session format to be determined through testing

**Conversation state on the wire (read from the 2026.09.28-64d2043 bundle).**
Cursor keeps a conversation as content-addressed blobs in the client's chat
store, and its service drives that store over the agent stream
(`agent.v1.AgentService/RunSSE`, client messages over
`aiserver.v1.BidiService/BidiAppend`). The protobuf-es descriptors in the
bundle's `index.js` give these fields:

- `AgentServerMessage.conversation_checkpoint_update` (field 3) carries a
  `ConversationStateStructure`; its `turns` (field 8) are the blob ids of
  `ConversationTurnStructure` blobs.
- `AgentServerMessage.kv_server_message` (field 4) carries a
  `KvServerMessage { 1: id, 2: get_blob_args { 1: blob_id }, 3: set_blob_args
{ 1: blob_id, 2: blob_data } }`. The client answers on
  `AgentClientMessage.kv_client_message` (field 3) with
  `KvClientMessage { 1: id, 2: get_blob_result { 1: blob_data, 2: error },
3: set_blob_result { 1: error } }`.
- `ConversationTurnStructure.agent_conversation_turn` (field 1) is an
  `AgentConversationTurnStructure { 1: user_message, 2: steps, 3: request_id }`:
  the blob id of a `UserMessage { 1: text, 2: message_id }` and the blob ids of
  `ConversationStep { 1: assistant_message { 1: text }, 2: tool_call,
3: thinking_message }` blobs.
- `AgentRunRequest.conversation_state` (field 1) is the
  `ConversationStateStructure` the client resumes.

A blob id is the SHA-256 of the blob's bytes. The client's KV handler stores a
`set_blob_args` blob under the id it is given and answers `get_blob_args` from
its store. On a checkpoint it stores the serialized `ConversationStateStructure`
under its SHA-256 and records that id as the chat's `latestRootBlobId`; the
chat's `meta.json` reports `hasConversation` when that id is set. A checkpoint
that arrives after `turn_ended` is marked `ineligible_terminal_turn`, so a
server sends it before `turn_ended`. On `--resume <id>` the client reloads the
structure from the chat's store and sends it as the run request's
`conversation_state`; the turns' contents stay in the client's store until
the server reads them with `get_blob_args`.

**What Agent Harbor's mocked endpoint serves.** `llm-api-proxy test-server
--agent-type cursor` (`crates/llm-api-proxy/src/cursor_proto.rs`, driven from
`src/main.rs`) ends each turn as the service does: it stores the turn's
`UserMessage` (the prompt), one `ConversationStep` holding the assistant text
(none when the text is empty) and the `ConversationTurnStructure` with
`set_blob_args`, waits for each `set_blob_result`, then sends a checkpoint
listing the run request's prior turns plus the new one, then `turn_ended`.
Tool steps are not recorded. When the run request names prior turns, the mock
reads each turn, its user message and its steps back with `get_blob_args`,
checks that each blob hashes to its id, and replays them as user and
assistant messages ahead of the new prompt in the model request. It keeps no
conversation of its own, so a resumed request carries only what the client
sent back.

**Measured on 2026.09.28-64d2043 (2026-11-15), against the mocked endpoint.**
A one-turn `cursor-agent --print --trust --output-format json <prompt>` run,
pointed at the mocked endpoint with `--endpoint`, `--agent-endpoint`,
`--repo-endpoint` and `--http-version 1.1` and authenticated by
`CURSOR_API_KEY` (exchanged at the mock), reports the chat id as the result's
`session_id`, stores every blob the mock sets, and records the chat as
`$XDG_CONFIG_HOME/cursor/chats/<md5>/<session_id>/` (`meta.json` with
`"hasConversation": true`, and `store.db`). A run with
`--resume <session_id>` (the id as a separate word) against a fresh mock exits 0
under the same id; its run request's `conversation_state` lists the recorded
turn, cursor-agent answers every `get_blob_args` for it, and the first model
request of the resumed turn carries the recorded turn's user message and
assistant text, then the new prompt. A newer chat in the same directory does
not reach it. Whether Cursor's real service reads a resumed conversation the
same way is not measured. Source: manual runs of the dev shell's binary and
the Cursor native-id arm
(`tests/e2e-tests/acp-client-runs-scenario/src/cursor_native_id.rs`, run by
`tests/cursor_native_id_arm.rs`) on 2026-11-15 (Agent Session Supervision M2
P7).

### Where are chat sessions stored?

**Confirmed locations:**

- **Linux/macOS**: `~/.cursor/` (verified through testing)
- **Windows**: `%USERPROFILE%\.cursor\` or `%APPDATA%\cursor\`
- **Project-local**: `.cursor/` in project directory

**Configuration files created:**

- `~/.cursor/cli-config.json`: CLI configuration (vim mode, permissions, network settings)
- `.cursor/mcp.json` or `~/.cursor/mcp.json`: MCP server configurations

**Session files**: The `cursor-agent ls` command lists available chats, and `--resume` accepts chat IDs. Session storage location within `~/.cursor/` to be determined through actual usage.

### What is the format of the persistent chat sessions?

**Status: UNKNOWN**

Session format not documented. Investigation required to determine:

- Serialization format (JSON/JSONL/binary)
- Structure and fields
- Whether trimming to specific points is feasible

### Reverse‑engineering policy for session formats

**Recommended procedure:**

1. Run minimal session: `cursor-agent chat "Create hello.py with one line"`
2. Locate session files in likely directories (`~/.cursor*`, `~/.config/cursor*`)
3. Inspect file format and structure
4. Test session resumption after manual edits
5. Document findings with version information

### How to run the agent with a set of MCP servers?

Cursor CLI supports MCP (Model Context Protocol) servers through configuration files:

**Configuration locations:**

- Project-scoped: `.cursor/mcp.json` (in project directory)
- Global: `~/.cursor/mcp.json` (user home directory)

Agent Harbor never adds `--approve-mcps` itself. A person who wants it passes
it after `--`; like every argument there, it reaches the Cursor CLI unchanged.
A launch's MCP servers are not only those of its session: the Cursor CLI also
reads the project's `.cursor/mcp.json` and the servers already in the
`~/.cursor/mcp.json` of the home it runs with.

**MCP management commands:**

```bash
# List configured MCP servers and their status
cursor-agent mcp list

# List available tools for a specific MCP server
cursor-agent mcp list-tools <identifier>

# Authenticate with an MCP server
cursor-agent mcp login <identifier>

# Disable an MCP server
cursor-agent mcp disable <identifier>
```

**Configuration file format** (`.cursor/mcp.json` or `~/.cursor/mcp.json`):
the standard `{"mcpServers": {"<name>": {…}}}` shape — `command`, `args` and
`env` for a stdio server, `url` (and `headers`) for a remote one. A plugin's
`mcp.json` may use `${CURSOR_PLUGIN_ROOT}`. Agent Harbor writes this
shape through Shared Agent Configuration delivery: `~/.cursor/mcp.json` of a
session-owned home, or a new, session-excluded `.cursor/mcp.json` in the
workspace, never over an existing one. Source:
<https://docs.grok.com/build/agents-window/plugins> and the local
`cursor-agent mcp` subcommands, checked 2026-12-04.

**Usage pattern:**

1. Create MCP configuration file in `.cursor/mcp.json` or `~/.cursor/mcp.json`
2. Authenticate if needed: `cursor-agent mcp login <identifier>`
3. List tools: `cursor-agent mcp list-tools <identifier>`
4. Use cursor-agent normally; MCP tools will be available

### Which program answers as `cursor-agent`

Agent Harbor finds Cursor CLI by its file name, `cursor-agent`
(`AH_CURSOR_BINARY` names another), and that name is not Cursor's alone:
the Grok package installs a `cursor-agent` launcher that runs Grok. Agent
Harbor starts the program as Cursor CLI only when the program answers as
Cursor CLI.

`AH_CURSOR_BINARY` names Cursor CLI's own program, for launches and for
the sign-in alike. The Cursor IDE does not answer as Cursor CLI, so a sign-in
through it is refused. Cursor CLI's executor makes the program absolute once,
when it is made: a relative path from Agent Harbor's own directory, a bare
name from Agent Harbor's `PATH`. The program it asks is then the program it
starts, whatever working directory the launch has.

- **The question.** `<program> --version`, bounded like every version probe,
  with no other argument. Its environment has none of `CURSOR_API_KEY`,
  `CURSOR_AUTH_TOKEN` and `CURSOR_API_ENDPOINT`, none of a server's secrets
  and none of the control-plane variables an ACP agent never gets. It is
  asked afresh on every launch: no kept answer from the version-probe cache
  decides it.
- **Cursor CLI's answer.** A line that is exactly `YYYY.MM.DD-<commit>`, the
  commit in lowercase hexadecimal, or `cursor-agent version` and a space in
  front of it (older builds). A version of that shape inside a longer line is not
  Cursor CLI's answer.
- **Any other answer**, or no answer: the launch stops before the program
  is started for it, and before a key, a login file or the launch's
  environment reaches it. The error names the
  program's path and the start of its first line of output (at most 120
  characters), both quoted (for example `"grok 2.0.25 (…)"`), and says how to
  name Cursor CLI instead: in
  `AH_CURSOR_BINARY`, in the ACP command, or first on `PATH`.
- **A probe that fails or times out** (a package runner gets two minutes,
  for a first fetch): the launch stops the same way; the error says the
  program could not be confirmed as Cursor CLI. Asked through a wrapper that
  changes the user, a question that did not answer in time may still be
  running, and the error says that, not that it was ended.
- **No file at a path:** the launch goes on, and its own attempt to start
  the program fails and names it. A bare name found on no `PATH` entry
  stops the launch as not found, also when the program is started through a
  wrapper that might look it up: through a wrapper only a path is asked.
- **The name** is matched in any case (`Cursor-Agent`, `CURSOR-AGENT.CMD`),
  because a file system that ignores case reaches the same program by it.
- **Other version probes.** Every other bounded `--version` probe of a
  command that runs Cursor CLI, by the rule the ACP gate uses below, runs in
  the same environment. That covers an ACP adapter's version for a launch,
  and an installed program's version when a session's program has changed
  (`installed_version::version_of`), decided by the program's own name also
  when an npm shim is started as `node <entry>`.

One public function asks it,
`ah_agents::cursor_identity::ensure_program_is_cursor_cli`. A
`ProbeContext` tells it how the launch starts the program: the `PATH` and
working directory, the variables the launch removes, and the wrapper the
program is started through. It returns the program that answered, and the
launch starts that program. Cursor CLI's executor answers
`AgentExecutor::check_program_identity` with it. It is asked:

- by every local launch of `ah agent start`, which `ah cursor`,
  `ah cursor-agent`, sessions and the tasks the REST server starts on its own
  host go through, in the local sandbox and without it: first in
  `prepare_agent_command_with_optional_request_capture`, before the remote
  relay or the launch is prepared;
- by `CursorAgent::launch`, before the launch is prepared;
- by Cursor's sign-in (`CursorAgent::launch_for_login_with_env`), before
  the sign-in starts;
- by an ACP client starting a command that runs `cursor-agent` or
  `cursor-cli`, directly or through an npm package runner (`npx`, `bunx`,
  `pnpx`, `pnpm dlx`, `yarn dlx`, `npm exec`, `bun x`; the runner is asked
  `<runner> <arguments up to the package> --version`, with `--` before
  `--version` for `npm`), found on the `PATH`
  the command is started with (`agent_init::spawn_and_initialize` and
  `agent_init::run_agent_with_inherited_stdio`), before it is started; the
  spawn then starts the program that answered and does not look the name up
  again;
- by the access point, first in its account selection for an adapter
  (`launch_credentials::select_for_adapter`), before remote mode is decided,
  an account is chosen or the remote LLM proxy is contacted: asked on the
  server's `PATH` and in its directory. The selection keeps the command that
  answered, which the session starts, or which the device relay wraps in
  remote mode (`launch_credentials::prepare_remote_launch`). Remote mode
  then refuses a Cursor CLI adapter
  (`remote_llm_proxy::acp_bridge::SERVED_BRIDGED_AGENTS`). The question is
  asked for every session, also one that joins an adapter already running,
  since no kept answer decides it; a new local adapter is asked again by the
  ACP spawn, about the same path;
- by the ACP model probes of `ah agent models` and of the access point's
  start-up, through the same ACP gate
  (`agent_init::refuse_another_program_named_cursor_agent`): a refused
  program is not probed; `ah agent models` reports why, and the access
  point logs it;
- by the capability probe of a Cursor CLI launch
  (`recovery_probe::probe_native_cli`, which a REST task's admission runs),
  before the probe runs the program with the launch's environment;
- by an enrolled executor starting a placed task whose program has Cursor
  CLI's name (`execute_agent`). It resolves a bare name once on the `PATH`
  the program gets, and refuses one found on none of it. It asks that path
  through the prefix the program is started through: the drop to the
  session's account, or `run-as-user` on Windows. So the question runs with
  the session's rights, in its working directory, and without the variables
  the program is started without (another session's id and sockets that the
  executor's own environment may carry). It asks after the session's account is decided and before the
  prompt file, the credential files, the Extras and the session's variables
  reach the program. The session then starts that same path. In a workspace
  with a `flake.nix`, that path runs inside `nix develop`: a `cursor-agent`
  that the flake would put first on `PATH` is not the one started.

Other agents' executors ask nothing: a Grok launch is not asked, whatever
its program is named.

### Credentials

Cursor CLI authentication methods:

**Primary authentication:**

- `cursor-agent login`: Interactive authentication with Cursor account (opens browser, stores tokens locally)
- `cursor-agent logout`: Sign out and clear stored authentication
- `cursor-agent status`: Check authentication status

**API key authentication:**

- `--api-key <key>`: Command-line flag
- `CURSOR_API_KEY`: Environment variable

**Credential Storage:**

The Cursor GUI stores its login in a SQLite database, which `ah credentials import cursor` reads (the CLI keeps its own store, below):

**Database location:**

- **macOS:** `~/Library/Application Support/Cursor/User/globalStorage/state.vscdb`
- **Windows:** `%APPDATA%\Cursor\User\globalStorage\state.vscdb`
- **Linux:** `~/.config/Cursor/User/globalStorage/state.vscdb`

**Token storage in database:**

- Table: `ItemTable`
- Keys: `cursorAuth/accessToken`, `cursorAuth/refreshToken`, `cursorAuth/cachedEmail`
- Values: JSON strings containing the actual tokens

**Configuration files (separate from credentials):**

- `~/.cursor/cli-config.json`: CLI settings and permissions
- `~/.cursor/mcp.json`: MCP server configurations
- `<project>/.cursor/cli.json`: Per-project CLI settings

**Agent Harbor credential handling:**

Agent Harbor automatically extracts the access token from the system Cursor database and passes it via `--api-key` flag, avoiding the need to copy the entire SQLite database.

A REST task's LLM provider key reaches `ah cursor-cli` as `CURSOR_API_KEY` in its environment, never
as `--llm-api-key`. At the provider's `--llm-api` endpoint the launcher keeps an exported
`CURSOR_API_KEY` (or `CURSOR_AUTH_TOKEN`) instead of a placeholder key. It passes
`CURSOR_API_KEY` to `cursor-agent` in the environment, so that key is on no command line; an
exported `CURSOR_AUTH_TOKEN`, and a key given as `--llm-api-key`, still reach `cursor-agent` as
`--auth-token` (internal issue record).

**How the CLI uses its credentials** (read from the `cursor-agent` 2026.10.14-941492e bundle;
the full account, with the remote LLM proxy's design, is
[Remote-LLM-Proxy-Cursor.md § How cursor-agent authenticates](../Remote-LLM-Proxy-Cursor.md#how-cursor-agent-authenticates)):

- Every request to `api2.cursor.sh` carries an access token (a JWT) as `Authorization: Bearer`.
- An API key is exchanged for that token at `POST https://api2.cursor.sh/auth/exchange_user_api_key`
  (the key as bearer, body `{}`, answer `{"accessToken", "refreshToken"}`), again whenever the token
  is within 300 seconds of its `exp`. That is the CLI's only refresh: it never sends a refresh grant
  and never presents the stored `refreshToken`. A login without an API key uses its token until the
  server refuses it.
- The CLI's own store is `AGENT_CLI_CREDENTIAL_STORE`: `file` (`$XDG_CONFIG_HOME/cursor/auth.json`
  on Linux, `~/.cursor/auth.json` on macOS), `memory`, or by default the macOS Keychain
  (`cursor-access-token`, `cursor-refresh-token`, `cursor-api-key`) and the file elsewhere. It is not
  the GUI's `state.vscdb`, which is what `ah credentials import cursor` reads.
- `HTTPS_PROXY` is honoured by every client (undici `ProxyAgent`; HTTP/2 over `CONNECT`), and TLS
  trusts `NODE_EXTRA_CA_CERTS` and, with `--use-system-ca`, the system store.

In remote LLM proxy mode `cursor-agent` runs with the placeholder key and the in-memory store; the
proxy answers its exchange and holds the real key or login (decisions Q45-Q46).

**Subscription-backed headless credential (AH).** `CURSOR_API_KEY` is the recommended CI/headless
auth and **draws the account's shared subscription usage pool** (same request pools as IDE/Cloud
Agents), so AH can treat it as a **shareable long-lived** credential rather than the opaque rotating
GUI session. Cross-agent comparison: [Agent-Subscription-Auth.md](../Agent-Subscription-Auth.md).

### Credential switching

Cross-agent design, methods M1-M6 and the decision rules: [Credential-Switching.md](Credential-Switching.md) (ACS-REQ1); protocol and record format: [Credential-Switching-Measurement.md](Credential-Switching-Measurement.md).

**Native login rewritten:** `~/.config/cursor/auth.json` (`accessToken`, `refreshToken`). **Routing:** `HTTPS_PROXY` + `NODE_EXTRA_CA_CERTS`, and one routing setting, `network.useHttp1ForAgent` in `~/.cursor/cli-config.json`: the agent turn is an HTTP/2 bidirectional stream the listener cannot carry. Connect RPCs answered by `llm-api-proxy test-server`. **Sessions:** `cursor-agent --trust -p` and the TUI.

Measured with `just probe-agent-credential-switch-versions` (every pinned version) and `just probe-agent-credential-switch-methods` (the default version and the versions installed on the measuring host); records in `agent-credential-switching/cursor.jsonl`. Cells: the account the retries carried (`B` = the new login; "kept A (n retries)" = every retry carried the old one), or for _next turn_ the account of the session's next turn after the switch; "turn failed" when the agent gave up the turn; in parentheses what else the run showed (a refresh grant, a revocation). Faults are the agent's retryable status, `401`, and none (next turn).

| Versions                                | native-file, 503                | native-file, 401       | native-file, next turn |
| --------------------------------------- | ------------------------------- | ---------------------- | ---------------------- |
| 2026.09.10-fd3934a – 2026.10.14-941492e | kept A (3 retries), turn failed | no retry (turn failed) | kept A                 |

| Versions                                | second-session-login, 503       | second-session-login, 401 | second-session-login, next turn | ui-login, 503                   | ui-login, 401          |
| --------------------------------------- | ------------------------------- | ------------------------- | ------------------------------- | ------------------------------- | ---------------------- |
| 2026.09.28-64d2043 – 2026.10.14-941492e | kept A (3 retries), turn failed | no retry (turn failed)    | kept A                          | kept A (3 retries), turn failed | no retry (turn failed) |

Measured 2026-10-26.

**What the runs show:**

- Cursor caches its access token (`cachedAccessToken`): no retry of a `503` and no next turn carries the rewritten login; a `401` fails the turn. Its reconnect back-off outlasts the 150 s run ("turn failed").
- **Second-session login** (`cursor-agent login` with `NO_OPEN_BROWSER`, which polls `/auth/poll`): completes; the running session keeps the old login.
- **UI login** (`/login` while the turn is pending): queued as a follow-up.

**Selected strategy:** Every measured version: **M6**.

**Needs a real test account:** The browser approval of `cursor-agent login`.

### Agent Harbor Output Options Mapping

Cursor CLI has comprehensive support for different output modes.

| AH Option                     | Values      | Cursor CLI Option             | Notes                                      |
| ----------------------------- | ----------- | ----------------------------- | ------------------------------------------ |
| `--output-format=text`        | text        | (default)                     | Full TUI with live updates                 |
| `--output-format=basic-text`  | basic-text  | `-p` / `--print`              | Line-by-line output without animations     |
| `--output-format=json`        | json        | `--output-format json`        | JSON at completion                         |
| `--output-format=stream-json` | stream-json | `--output-format stream-json` | Real-time JSON streaming (default)         |
| `--non-interactive`           | -           | `-p` / `--print`              | Non-interactive mode, exits after response |

**Non-Interactive Mode:**

Cursor CLI supports non-interactive execution via the `-p` / `--print` flag:

```bash
cursor-agent -p "Find bugs and fix them"
cursor-agent --print "Generate unit tests"
```

In this mode, Cursor CLI:

- Executes the prompt and prints the response to stdout
- Exits after completing the response (no follow-up prompts)
- Suitable for scripting, CI/CD pipelines, and automation
- Can be combined with `--output-format json` or `--output-format stream-json` for machine-readable output
- Thinking events are suppressed in print mode

**Known Issue:** There are reports of the process not exiting properly in some cases when using `-p` mode.

**Supported Combinations:**

| Agent TUI Style | Output Format | Output Flavor | Supported | Cursor CLI Args                         |
| --------------- | ------------- | ------------- | --------- | --------------------------------------- |
| animated        | text          | native        | ✓         | `--output-format text`                  |
| basic           | text          | native        | ✓         | `--output-format text`                  |
| non-interactive | text          | native        | ✓         | `-p --output-format text`               |
| animated        | json          | native        | ✓         | `--output-format json`                  |
| basic           | json          | native        | ✓         | `--output-format json`                  |
| non-interactive | json          | native        | ✓         | `-p --output-format json`               |
| animated        | stream-json   | native        | ✓         | `--output-format stream-json` (default) |
| basic           | stream-json   | native        | ✓         | `--output-format stream-json`           |
| non-interactive | stream-json   | native        | ✓         | `-p --output-format stream-json`        |
| \*              | \*            | ah            | ✓         | Normalized by Agent Harbor              |

Notes:

- Cursor CLI supports all output format combinations
- `-p` / `--print` enables non-interactive mode (exits after response)
- In `basic` mode, Agent Harbor stays running for follow-up prompts
- `stream-json` is the default output format, emitting NDJSON events
- Output flavor `ah` is handled by Agent Harbor's normalization layer

### Model Selection

Cursor CLI supports multiple frontier models from various providers:

**Available Models:** the account's list, printed by `cursor-agent models`
or `cursor-agent --list-models`. A model ID accepts bracketed parameters,
e.g. `'claude-opus-4-8[context=1m,effort=high,fast=false]'`; the config file
holds `model{modelId,…,maxMode}` and `modelParameters` (local
`cursor-agent --help`, 2026.11.10-731fb78, checked 2026-12-04).

**Selection Methods:**

1. **Interactive `/model` command**: Type `/model` during a session to see and switch models
2. **CLI `-m, --model` flag**: Specify model at launch (e.g., `cursor-agent --model '<id>[effort=high]'`)

**Programmatic Model Discovery:**

Cursor provides an API endpoint to list available models:

```bash
curl -H "Authorization: Bearer <token>" https://api.cursor.com/v0/models
```

This endpoint returns recommended models for the background agent.

**Agent Harbor Integration:**

```bash
# List available models for Cursor
ah agent models --agent cursor

# Start with specific model
ah agent start --agent cursor --model <id from cursor-agent models>
```

### Skill Files

Cursor discovers skill files in `.agents/skills/`, `.cursor/skills/`,
`~/.agents/skills/` and `~/.cursor/skills/`, and for compatibility in
`.claude/skills` and `.codex/skills` (and the same under `~`). Frontmatter:
`name` (must equal the folder name), `description`, `paths` (globs),
`disable-model-invocation`, `icon`, `color`, `metadata`. A skill is invoked
with `/name`. Skills are loaded on demand to keep context lean. Source:
<https://docs.grok.com/build/agents-window/skills>, checked 2026-12-04.

### Commands, rules and subagents

- **Commands:** `.cursor/commands/*.md` (project) and `~/.cursor/commands/`
  (user), plain Markdown; arguments are appended. The docs steer users to
  skills (`/migrate-to-skills`).
- **Rules:** `.cursor/rules/**/*.mdc` with frontmatter `description`, `globs`
  (comma-separated) and `alwaysApply`; `AGENTS.md` at the root and in
  subdirectories. See [Cursor.md](Cursor.md#rules).
- **Subagents:** `.cursor/agents/*.md` (the legacy CLI reads only the project
  directory); frontmatter `name`, `description`, `model`, `readonly`,
  `is_background`; there is no `tools` field.

Sources: <https://docs.grok.com/build/agents-window/rules>,
<https://docs.grok.com/build/agents-window/subagents>, checked 2026-12-04.

Agent Harbor's `supports_skills()` returns `true` for Cursor CLI. When `--use-desktop-skill` is set, the desktop automation skill is delivered to `~/.cursor/skills/desktop-automation/SKILL.md` of a session-owned home, and reported `unsupported` in a launch on the user's own home.

### Known issues and quirks

- **Platform support**: Linux, macOS, Windows - cross-platform
- **Model availability**: the account's model list (`cursor-agent models`); requires a Cursor subscription
- **Proprietary**: Source code not publicly available
- **CI integration**: `--print` mode with `--output-format json` for automation
- **Security**: Can execute shell commands and modify files; `--force` flag allows commands unless explicitly denied
- **Background mode**: `--background` flag starts in background with composer picker
- **Shell integration**: `install-shell-integration` and `uninstall-shell-integration` commands for zsh
- **Auto-updates**: `cursor-agent update` or `cursor-agent upgrade` command available
- **MCP support**: Full MCP server integration via configuration files
- **nixpkgs availability**: Available as `cursor-cli` in nixpkgs-unstable (binary: `cursor-agent`)

## Additional Commands

**Shell integration:**

```bash
cursor-agent install-shell-integration    # Add to ~/.zshrc
cursor-agent uninstall-shell-integration  # Remove from ~/.zshrc
```

**Updates:**

```bash
cursor-agent update     # Update to latest version
cursor-agent upgrade    # Alias for update
```

**Session management:**

```bash
cursor-agent create-chat        # Create new empty chat, returns ID
cursor-agent ls                 # List available chats
cursor-agent resume             # Resume latest chat
cursor-agent --resume <chatId>  # Resume specific chat
```

## Integration with Agent Harbor

**Available in flake.nix**: Yes, as `pkgs.cursor-cli` (nixpkgs-unstable)

**Binary name**: `cursor-agent`

**Recommended for testing**:

- Use `--print` mode for non-interactive testing
- Use `--output-format json` for parsing
- Set `CURSOR_API_KEY` for automated authentication
- Monitor filesystem changes externally (Agent Harbor does not install `hooks.json` hooks for Cursor CLI yet)

**Limitations for Agent Time Travel**:

- Agent Harbor does not yet register `hooks.json` hooks (which exist, see [Support for custom hooks](#support-for-custom-hooks))
- Requires external monitoring for filesystem snapshots
- Can parse JSON output to track tool executions

## Live-upgrade declaration

The per-agent part of [Live-Upgrades.md § Session Activity, Checkpoints and Restart Capture](../Live-Upgrades.md#session-activity-checkpoints-and-restart-capture)
(fields defined in its § Per-agent declarations). Only the composer's screen
is measured; every other field is an assumption or unmeasured (☐ pending
approval, SAC-M8, 2026-12-10).

| Field              | Declaration                                                                                                                                                                                                                                                                                                                                           |
| ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `resume`           | `cursor-agent --resume <chatId>` (§ Session continuation); not in `session_forker.rs`.                                                                                                                                                                                                                                                                |
| `quit`             | none measured, so a Cursor CLI session cannot be stopped for an upgrade.                                                                                                                                                                                                                                                                              |
| `idle_prompt`      | measured on 2026.11.10-731fb78 (SAC-M8 harness, 2026-12-10): `→` and a space after the row's indentation. The composer is a block drawn in a background colour alone: the input row sits between two blank padding rows, with only the model and workspace rows below the block. The slash-command menu points at its selected row with the same `→`. |
| `turn_end_report`  | the `stop` hook in `~/.cursor/hooks.json` → `ah agent turn-boundary ended` (Agent-Notification-Channel.md § TUI injection).                                                                                                                                                                                                                           |
| `sub_agent_report` | none known.                                                                                                                                                                                                                                                                                                                                           |
| `background_store` | unknown.                                                                                                                                                                                                                                                                                                                                              |
| `watcher_classes`  | unknown.                                                                                                                                                                                                                                                                                                                                              |
| `rearm`            | unmeasured.                                                                                                                                                                                                                                                                                                                                           |
| `resume_behavior`  | unmeasured.                                                                                                                                                                                                                                                                                                                                           |
| `draft`            | measured on 2026.11.10-731fb78: the input row's text. An empty composer shows the placeholder `Add a follow-up` (drawn dim, as is the `→` before it), which reads as empty; a typed line replaces it. A draft of more than one row is not readable. The placeholder before the first turn was not captured.                                           |
| `quirks`           | the workspace-trust dialog ("Workspace Trust Required", `[a] Trust this workspace`) opens in a folder not yet trusted and takes the key typed at it.                                                                                                                                                                                                  |
| `tested_versions`  | none: only the composer's screen was measured, on 2026.11.10-731fb78.                                                                                                                                                                                                                                                                                 |
