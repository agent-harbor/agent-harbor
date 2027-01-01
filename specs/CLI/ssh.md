# AH CLI: Remote Sessions (SSH and WinRM)

[← Back to CLI Overview](README.md)

---

## Remote Session Launchers (`ah ssh`, `ah winrm`)

Commands for launching and attaching to remote agent sessions directly over standard remote access protocols.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines invocation syntax, terminal multiplexing hooks, and transport flags. For remote agent architecture, filesystem virtualization, and host execution modes, see the domain specification: [SSH-Remote-Sessions.md](../SSH-Remote-Sessions.md).

### ah ssh

```text
ah ssh [USER@]HOST[:PORT] [OPTIONS] [-- AGENT_COMMAND...]

DESCRIPTION
  Run a remote agentic session over SSH (Linux and macOS targets).
  By default, executes in in-place mode on the remote host filesystem.

OPTIONS
  -i, --identity <FILE>        SSH private key file
  --agentharborfs              Enable AgentHarborFS copy-on-write overlay backend
  --sandbox <PROFILE>          Run inside a sandboxed profile on the remote host
  --workspace <DIR>            Remote workspace directory to target
  --non-interactive            Run in batch/headless mode without interactive TTY
  --json                       Stream remote session events in JSON format
```

BEHAVIOR:

- **Default Mode**: Operates in-place on the target host filesystem without sandboxing.
- **Not available**: Where a handed-over sandbox spec is refused ([Sandbox-Spec § Crossing process boundaries](../Sandboxing/Sandbox-Spec.md#crossing-process-boundaries)), no remote session is started (exit code `2`).
- **PTY Forwarding**: Allocates an interactive remote PTY by default, handling terminal resizing (SIGWINCH) and raw input passthrough.
- **Recording**: Transparently multiplexes remote execution into the local session recorder.

### ah winrm

```text
ah winrm [USER@]HOST[:PORT] [OPTIONS] [-- AGENT_COMMAND...]

DESCRIPTION
  Run a remote agentic session over WinRM (Windows targets).
  Shares the session model and modes with `ah ssh`.

OPTIONS
  --auth <METHOD>              Authentication method (negotiate, basic, certificate)
  --agentharborfs              Enable WinFsp copy-on-write snapshot overlay
  --sandbox <PROFILE>          Run inside Windows sandbox profile
```

---

[← Back to CLI Overview](README.md)
