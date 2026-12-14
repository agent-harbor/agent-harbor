# AH CLI: Terminal User Interface (TUI)

[← Back to CLI Overview](README.md)

---

## 1) TUI

- `ah` — Launches the preferred UI selected by config key `ui` (`tui` by default, `webui` when configured); with `tui` it is `ah tui`.
- `ah tui [--multiplexer <auto|tmux|zellij|screen|ah>] [--name <NAME>] [--remote-server <NAME|URL>]` — Auto-attaches to or launches the configured multiplexer session, then starts the **manager window** within it: all sessions, laid out as the WebUI's task details page, with the sessions sidebar on the left and the details sidebar on the right ([TUI-PRD.md → Window Kinds](../TUI-PRD.md#window-kinds-pinned-and-manager), TWK-AREQ2 and TWK-AREQ4). See [TUI-PRD](../TUI-PRD.md) for full UI details and flows.
- `ah tui dashboard [--remote-server <NAME|URL>] [--api-key <KEY>] [--bearer-token <TOKEN>] [--name <NAME>]` — Launches the manager window directly (for use within multiplexer windows). `dashboard` does not accept `--multiplexer`; multiplexer management belongs to the parent `ah tui` entrypoint. The dashboard screen (the card grid) is reached from the manager window with `keys:open-dashboard`.
- A window pinned to one session, without the sessions sidebar, is started by the direct launchers (`ah <agent>`, [direct-launchers.md → The session viewer](direct-launchers.md#the-session-viewer)), by `ah agent start` in interactive mode and by `ah session attach`; `ah tui` never starts one itself (its task launches do, TWK-AREQ2).
- `ah tui acp-client --acp-agent-cmd <CMD> [--model <MODEL>] [--prompt <TEXT>] [--non-interactive] [--output-format <text|json|stream-json|basic-text>] [--session-home <PATH>] [--task-manager-socket <PATH>] [--stdio-bridge]` — Accepted ACP client entrypoint for driving external ACP-compatible agents from the TUI stack. With `--stdio-bridge` (used by `ah agent start --acp-stdio`) it does not drive the agent: it runs the agent with its own stdin and stdout, launched as a driven agent is (session home as `HOME`, control-plane environment removed, its own process group), and exits when the agent does, failing when the agent fails. It refuses `--prompt` and `--model`: the caller opens the agent's sessions, so it sends their prompts and chooses their models (`session/set_model`) itself.
- The main `ah tui` command handles multiplexer session management; the `dashboard` subcommand runs the manager window.
- With `--remote-server` (or configured `remote-server`), the same dashboard is presented, but task windows may attach to remote sessions over SSH. See [Multi‑OS Testing](../Multi-OS-Testing.md) for details on QUIC control plane, SSH via HTTP CONNECT, and client‑side relay in hybrid fleets.

The default value of the `tui.multiplexer` configuration value is `auto` which attempts to detect whether the `ah tui` command was launched in an already supported terminal or a multiplexer. If a supported terminal is detected, the `ah tui` invocation is replaced with an `ah tui dashboard` process (i.e. using exec), which draws the manager window.

When multiplexer is set to a specific value, `ah tui` attaches to an existing AH session of the specified multiplexer or launches a new one. When the default session already exists and no `--name` is given, a new isolated instance is auto-generated (named "2", "3", etc.) so multiple dashboards can run side-by-side.

### `--name <NAME>` (Multi-Dashboard Isolation)

The `--name` flag creates a fully isolated dashboard instance. Each named instance derives:

- A **separate tmux socket** (`agent-harbor-<NAME>`) so session state is independent.
- A **separate session name** and **log file** to avoid collisions between concurrent dashboards.
- The instance name is exported as `AH_INSTANCE_NAME` for subsystems that need it.

For example, `ah tui --name dev` starts a "dev" dashboard that runs alongside the default one without interference.

**Validation**: names must be ASCII alphanumeric, hyphens, or underscores, and at most 32 characters.

**Auto-naming**: when no `--name` is given and a default dashboard session already exists, the next available numeric name ("2", "3", ..., "99") is chosen automatically, falling back to `pid-<PID>` if all slots are occupied.

### Multiplexer window references

A session's window and pane references are recorded when the session is created
and used for its whole lifetime — to attach to it, to send it input, and to tear
it down.

**Invariant: a reference resolves to the same pane for as long as the session
exists.** Creating a later session must never change which pane an earlier
session's reference addresses.

This is a correctness requirement rather than a convenience. A reference that
silently re-points sends one session's input to another session's pane and tears
down the wrong window on cleanup — a cross-session failure that produces no
error at the point where it occurs.

Multiplexer backends must therefore append new windows rather than inserting
them at an index that shifts existing windows. Where a backend can only express
positional insertion, it must resolve and store an identifier that later
positional changes cannot invalidate.

### Arena Mode (TUI Feature)

**Implementation Status**: ✅ **IMPLEMENTED** (February 2026) — Arena mode is a TUI-level feature activated from draft cards in the dashboard. It has no dedicated CLI subcommand; instead, it is controlled via the dashboard UI and configuration keys.

Arena mode launches two agents side by side on the same task for blind comparison and ELO-based ranking. See [ArenaMode.md](../ArenaMode.md) for the full specification and [TUI-PRD.md § Arena Mode](../TUI-PRD.md#arena-mode) for TUI-specific implementation.

**Configuration** (applies to both TUI and programmatic launches):

```toml
[agent]
# Non-interactive arena: agents run to completion on a single prompt (default: true).
arena-non-interactive = true
```

CLI equivalent (config key mapping): `--agent-arena-non-interactive <true|false>` or env var `AH_AGENT_ARENA_NON_INTERACTIVE`.

**Dashboard interaction** (no CLI subcommand):

- Arena mode is toggled via the `⚔ ARENA` button on draft cards in `ah tui dashboard`.
- Arena launch defaults to `SplitMode::Vertical` when no split mode is specified.
- Winner selection ("Keep Left" / "Keep Right") is done via mouse clicks or keyboard shortcuts within the dashboard.

⏳ **Planned**: A direct CLI launch path (`ah task --arena`) for scripted/CI arena comparisons is not yet implemented. Currently arena launches are only available through the TUI dashboard.

---

[← Back to CLI Overview](README.md)
