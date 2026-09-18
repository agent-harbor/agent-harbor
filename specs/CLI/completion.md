# AH CLI: Shell Completion

[← Back to CLI Overview](README.md)

---

### 9) Shell Completion

#### ah shell-completion install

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

#### ah shell-completion script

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

#### ah shell-completion complete — Provisional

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

#### ah acp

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
  --idle-timeout <DURATION>  Idle shutdown when daemonized (default: 24h; only with daemonize=auto)
```

BEHAVIOR:

- Endpoint resolution order: explicit transport flags → `--endpoint` → config keys (`acp.socket-path` / `acp.ws-url`) → platform default UDS path.
- `daemonize=auto`: if no server is running, start it in the background (prefer installer-provisioned service; otherwise double-fork/LaunchAgent/Scheduled Task/DETACHED_PROCESS), then connect; enforces idle shutdown (default 24h). For a UDS endpoint, `ah acp` first attempts to connect; on failure it spawns `ah server --acp-uds <socket>` and retries, removing stale sockets when necessary.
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
