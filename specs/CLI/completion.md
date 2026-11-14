# AH CLI: Shell Completion

[← Back to CLI Overview](README.md)

---

## 9) Shell Completion

### ah shell-completion install

```text
ah shell-completion install [--shell <bash|zsh|fish|powershell|elvish>] [--dest <DIR>] [--force]

DESCRIPTION
  Install the completion script for your shell.

OPTIONS
  --shell <SHELL>               Shell type (bash|zsh|fish|powershell|elvish). Defaults to detection from $SHELL
  --dest <DIR>                  Install directory. Defaults to a standard per-shell user location
  --force                       Overwrite existing file if present
```

DEFAULT INSTALL LOCATIONS:
bash: ~/.local/share/bash-completion/completions/ah
zsh: ~/.zsh/completions/\_ah (ensures fpath contains ~/.zsh/completions)
fish: ~/.config/fish/completions/ah.fish
powershell: ah.ps1 in the selected completion directory
elvish: ah.elv in the selected completion directory

NOTES:

- Creates parent directories when needed.
- Refuses to overwrite an existing completion file unless `--force` is supplied.

### ah shell-completion script

```text
ah shell-completion script [SHELL]

DESCRIPTION
  Print the completion script to stdout.

ARGUMENTS
  SHELL                         Shell type (bash|zsh|fish|powershell|elvish). When omitted, detected from $SHELL
```

USAGE:

```bash
# Bash (per-user)
mkdir -p ~/.local/share/bash-completion/completions && \
 ah shell-completion script bash > ~/.local/share/bash-completion/completions/ah

# Zsh
mkdir -p ~/.zsh/completions && \
 ah shell-completion script zsh > ~/.zsh/completions/_ah && \
 echo 'fpath=(~/.zsh/completions $fpath); autoload -U compinit && compinit' >> ~/.zshrc

# Fish
mkdir -p ~/.config/fish/completions && \
 ah shell-completion script fish > ~/.config/fish/completions/ah.fish

# PowerShell (current session)
ah shell-completion script powershell | Out-String | Invoke-Expression
```

NOTES:

- Scripts are generated from the CLI definition (`clap_complete`).

### ah shell-completion complete — Provisional

```text
ah shell-completion complete [--shell <SHELL>] [--line <LINE>] [--cursor <N>]

DESCRIPTION
  Validate a dynamic-completion request for the current input line.

OPTIONS
  --shell <SHELL>               Shell type (bash|zsh|fish|powershell|elvish). Defaults to detection
  --line <LINE>                 Full command line buffer. Required in the current implementation
  --cursor <N>                  Cursor position in bytes. Defaults to the end of --line
```

BEHAVIOR:

- Current implementation validates `--cursor <= --line.len()` and exits successfully without emitting suggestions. Generated static shell scripts from `script`/`install` provide the working completion behavior today.
- Future dynamic completion may emit one suggestion per line and use context sources such as repo branches, agents, flags, paths, and workspaces.

NOTES:

- The exact dynamic sources (e.g., listing branches or workspaces) are described in the relevant sections of this spec (see Branch autocompletion under Tasks).
- `ah shell-completion complete` completes **the `ah` command line**. It is not the surface editors use to complete _prompt text_; that is `ah autocomplete`, below.

### ah autocomplete

```text
ah autocomplete (--line <LINE> [--cursor <N>] | --trigger <slash|tilde|at> --needle <TEXT>)
                [--cwd <DIR>] [--limit <N>] [--json]

DESCRIPTION
  Complete a prompt-text trigger token. This is the completion surface the
  editor integrations call so that they offer the same vocabulary as the TUI
  dashboard's prompt textarea instead of inventing their own.

OPTIONS
  --line <LINE>                 Prompt line to tokenize
  --cursor <N>                  Cursor position within --line, in bytes. Defaults to the end of --line
  --trigger <slash|tilde|at>    Trigger symbol, when the caller has already tokenized the line
  --needle <TEXT>               Text typed after the trigger symbol, excluding the symbol
  --cwd <DIR>                   Directory to resolve workspace files against. Defaults to the current directory
  --limit <N>                   Maximum candidates to return (default 25)
  --json                        Emit the full response as JSON (global flag)
```

BEHAVIOR:

- **Triggers.** `/` and `~` complete filesystem paths; `@` completes VCS-tracked workspace files. These MUST match `Trigger::Slash`, `Trigger::Tilde` and `Trigger::At` in the TUI dashboard's inline autocomplete. The backtick command palette is deliberately NOT offered: it is a dashboard-only surface.
- **Token rules.** A trigger is recognized only at a token start — the start of the cursor's row, or immediately after whitespace, `"` or `'`. A trigger character in the middle of a token stays literal, so `src/lib.rs` and `user@example.com` do not open a menu. The needle runs from just after the trigger to the cursor and may itself contain `/` or `.`.
- **Empty needles.** `/` and `~` return candidates for an empty needle; `@` requires at least one character. This matches the dashboard.
- `//` returns no candidates: it is an invalid token in the dashboard's UX, and completing it to the filesystem root would be a different answer from the one the dashboard gives.
- **`replacement` includes the trigger character.** A client replaces the whole token, trigger included — the same contract the dashboard's selection commit has. Directory candidates end with `/` so a client can keep the menu open and descend.
- Path candidates come from the same `ah_core::autocomplete::complete_filesystem_paths` the REST autocomplete endpoint uses: case-insensitive prefix match on the final path segment, directories first.
- `@` candidates are fuzzy-matched with the dashboard's nucleo configuration (`CaseMatching::Ignore`, `Normalization::Smart`, `AtomKind::Fuzzy`) and the dashboard's basename bonus, so a basename match outranks an incidental path match.
- Outside a repository, `@` returns no candidates rather than failing.
- With no active trigger the command succeeds and reports `"trigger": null` with an empty `items` list, so a client may call it on every keystroke.

OUTPUT:

With `--json`:

```json
{
  "trigger": "at",
  "needle": "editor.rs",
  "tokenStart": 12,
  "tokenEnd": 22,
  "items": [
    {
      "label": "crates/ah-core/src/editor.rs",
      "replacement": "@crates/ah-core/src/editor.rs",
      "kind": "workspace-file",
      "score": 276
    }
  ]
}
```

- `tokenStart` and `tokenEnd` are byte offsets into `--line` delimiting the span a candidate replaces. They are `null` in the `--trigger`/`--needle` form, where the caller already knows the span.
- `kind` is `file`, `directory` or `workspace-file`.

Without `--json`, one `replacement` per line, so a client with no JSON parser (notably a Vim 9 `omnifunc`) can still consume it.

EXAMPLES:

```bash
# What the editor integrations run
ah autocomplete --json --line 'please read @editor.rs' --cursor 22

# Pre-tokenized form
ah autocomplete --json --trigger slash --needle 'etc/ho'
```

NOTES:

- Editor integrations pass `$AH_PROMPT_WORKSPACE` as the working directory, because the prompt scratch file itself lives in the temp directory. See [Editor scratch-file contract](task.md#editor-scratch-file-contract).

### ah acp

```text
ah acp [OPTIONS]

DESCRIPTION
  Connect to an ACP access point. For ACP endpoints, acts as a thin byte-forwarding bridge over WS/UDS/stdio. For Harbor REST servers, translates REST/SSE TaskEvents into ACP `session/update` and forwards ACP RPCs upstream.

OPTIONS
  --endpoint <URL|PATH>      Access point WS URL or UDS path (defaults to platform ACP socket path)
  --ws                       Force WebSocket transport (overrides endpoint type)
  --uds                      Force Unix socket transport (overrides endpoint type)
  --remote-server <NAME|URL> Target Harbor REST server for REST→ACP bridging
  --session <SESSION_ID>     Load and attach to an existing ACP session on startup
  --daemonize <auto|never|disabled>
                              Behavior when no access point is running (config key: `acp.daemonize`; default: auto)
  --idle-timeout <SECS>      Idle shutdown of the daemon it spawns (only with daemonize=auto); when omitted the daemon uses `daemon.idle-timeout-secs` (default 24h)
```

BEHAVIOR:

- Endpoint resolution order: explicit transport flags → `--endpoint` → config keys (`acp.socket-path` / `acp.ws-url`) → platform default UDS path.
- `daemonize=auto`: if no server is running, start it in the background (prefer installer-provisioned service; otherwise double-fork/LaunchAgent/Scheduled Task/DETACHED_PROCESS), then connect; the spawned daemon idles out after `--idle-timeout` when given, else `daemon.idle-timeout-secs` (default 24h), and not while it holds an active fleet enrollment. For a UDS endpoint, `ah acp` first attempts to connect; on failure it spawns `ah server --acp-uds <socket>` and retries, removing stale sockets when necessary.
- `daemonize=never`: run the hybrid access-point bridge inline in the `ah acp` process over stdio; no multi-client reuse—session dies with the process. If no access point is reachable, this spins up the same stdio ACP transport used by the access-point daemon.
- `daemonize=disabled`: refuse to start a daemon; error if none is running.
- REST bridge mode (`--remote-server`): streams REST SSE TaskEvents as ACP `session/update`; ACP RPCs become REST calls.
- Session sharing: ACP permits multiple drivers; `--session` uses standard `session/load` to join an existing session and receives the same `session/update` stream (including echoes of its own actions). All connected clients see the same updates; no Harbor-specific policy or roles are required.
- Motivation: a shared access point allows multiple `ah acp` invocations/clients to observe and drive the same ACP session concurrently while Harbor owns execution, edits, and snapshots.

EXAMPLES (updated):

```bash
# Use local default UDS; auto-start daemon if missing
ah acp

# Connect to remote WS access point
ah acp --endpoint wss://ah.example.com/acp/v1/connect

# Bridge to REST server without daemon auto-start
ah acp --remote-server https://ah.example.com --daemonize=disabled

# Bridge to REST server without daemon auto-start
ah acp --remote-server staging --daemonize=disabled
```

---

[← Back to CLI Overview](README.md)
