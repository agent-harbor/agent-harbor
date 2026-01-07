# Terminal Multiplexers: TUI Runtime Behavior and Status

## Overview

This document tracks the **actual runtime behavior** of each terminal emulator and multiplexer when used with the Agent Harbor TUI (`ah tui`). It complements `MUX.status.md` (which tracks implementation progress) by documenting real-world usage, known issues, workarounds, and user-facing behavior.

**Purpose:** Help developers and users understand what works, what doesn't work, and what problems exist when running the TUI with each multiplexer/terminal backend.

**Scope:** This document focuses on:

- TUI dashboard launch behavior
- Task layout creation (editor pane + agent pane + optional log panes)
- Pane/window management during task execution
- Session attachment and reattachment
- Known issues, bugs, and workarounds
- Platform-specific quirks
- User experience observations

**Related Documents:**

- `MUX.status.md` - Implementation progress tracking (specs, code, tests)
- `TUI-Multiplexers-Overview.md` - High-level architecture overview
- `specs/Public/Terminal-Multiplexers/<Tool>.md` - Individual multiplexer specifications

---

## Status Legend

- ✅ **Working** - Feature works as expected
- ⚠️ **Partial** - Feature works with limitations or quirks
- ❌ **Broken** - Feature does not work
- 🚫 **Not Supported** - Feature is not supported by this multiplexer (by design or technical limitation)
- 🚧 **Not Implemented** - Feature is planned but not yet implemented in Agent Harbor
- 🔧 **Workaround Available** - Issue has a known workaround
- 🐛 **Known Bug** - Documented bug with issue tracker reference
- 📝 **Not Tested** - Feature has not been tested yet
- ⏳ **In Progress** - Issue is being actively worked on

---

## Testing Methodology

### Manual Testing Checklist

For each multiplexer, test the following scenarios:

1. **Basic TUI Launch**
   - [ ] Launch TUI with explicit multiplexer selection: `ah tui --multiplexer <type>` (outside any session)
   - [ ] Launch TUI with auto-detection: `ah tui` (should detect and attach to existing session, or create new one)

2. **Task Creation and Layout**
   - [ ] Create a new task from the dashboard
   - [ ] Verify editor pane is created and focused
   - [ ] Verify agent pane is created
   - [ ] Verify panes are properly sized (default split)
   - [ ] Verify pane titles/labels are set correctly

3. **Task Execution**
   - [ ] Run a simple command in the agent pane
   - [ ] Verify command output appears in the correct pane
   - [ ] Switch focus between editor and agent panes
   - [ ] Verify keyboard input goes to the correct pane

4. **Complex Layouts**
   - [ ] Create multiple tasks (3+ tasks)
   - [ ] Verify each task gets its own window/tab
   - [ ] Switch between task windows/tabs
   - [ ] Verify no pane/window leakage between tasks

5. **Session Management**
   - [ ] Detach from TUI session (if supported)
   - [ ] Reattach to existing TUI session
   - [ ] Verify session state is preserved (tasks, panes, layout)

6. **Cleanup**
   - [ ] Exit TUI gracefully (Ctrl+C or quit command)
   - [ ] Verify all panes/windows are properly closed
   - [ ] Verify no stray multiplexer sessions remain

7. **Error Handling**
   - [ ] Launch TUI when multiplexer is not installed
   - [ ] Launch TUI with misconfigured multiplexer
   - [ ] Kill a pane manually and observe TUI behavior

### Automated Testing Status

Each multiplexer's automated test coverage is tracked in `MUX.status.md`. This section links to relevant automated tests:

- **Unit Tests**: `crates/ah-mux/src/<tool>.rs` - Test helpers and mock functionality
- **Integration Tests**: `crates/ah-mux/tests/integration_tests.rs` - Real multiplexer interaction
- **TUI Scenario Tests**: `crates/ah-tui/tests/` - End-to-end TUI workflows with golden snapshots

---

## Multiplexer Behavior Matrix

| Multiplexer      | Platforms       | Basic Launch | Task Layout | Multi-Task | Session Attach | Cleanup | Overall Status |
| ---------------- | --------------- | ------------ | ----------- | ---------- | -------------- | ------- | -------------- |
| tmux             | Linux/macOS/BSD | 📝           | 📝          | 📝         | 📝             | 📝      | 📝             |
| GNU Screen       | Linux/macOS/BSD | 📝           | 📝          | 📝         | 📝             | 📝      | 📝             |
| Zellij           | Linux/macOS/BSD | 📝           | 📝          | 📝         | 📝             | 📝      | 📝             |
| Kitty            | Linux/macOS     | ✅           | ⚠️          | ✅         | 🚫             | ✅      | ⚠️             |
| WezTerm          | Linux/macOS/Win | 📝           | 📝          | 📝         | 📝             | 📝      | 📝             |
| iTerm2           | macOS           | 📝           | 📝          | 📝         | 📝             | 📝      | 📝             |
| Ghostty          | Linux/macOS     | 📝           | 📝          | 📝         | 📝             | 📝      | 📝             |
| Tilix            | Linux           | ✅           | ⚠️          | ✅         | 🚫             | ✅      | ⚠️             |
| Windows Terminal | Windows         | 📝           | 📝          | 📝         | 📝             | 📝      | 📝             |
| Neovim           | Cross-platform  | 📝           | 📝          | 📝         | 📝             | 📝      | 📝             |
| Vim              | Cross-platform  | 📝           | 📝          | 📝         | 📝             | 📝      | 📝             |
| Emacs            | Cross-platform  | 📝           | 📝          | 📝         | 📝             | 📝      | 📝             |

---

## Per-Multiplexer Runtime Status

### tmux (Linux, macOS, BSD)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- BSD: 📝
- Windows: 📝 (via WSL only)

**Prerequisites:**

- tmux 2.x or later recommended
- Installation via system package manager: `apt install tmux` (Debian/Ubuntu), `brew install tmux` (macOS)
- No additional configuration required for basic operation

**How it works:**

- Uses `tmux` CLI interface
- Server auto-starts on first command
- Session management via UNIX socket (selected via `TMUX`/`-L`/`-S`)
- Working directory per pane via `-c <cwd>` flag
- Commands can be started directly in `new-window`/`split-window` or via `send-keys`

See [tmux.md](tmux.md) for detailed configuration and usage.

#### Basic TUI Launch

- **Outside session:** 📝
- **Inside session:** 📝
- **Auto-detection:** 📝

#### Task Layout Creation

- **Editor pane creation:** 📝
- **Agent pane creation:** 📝
- **Pane sizing:** 📝
- **Pane titles:** 📝

#### Multi-Task Management

- **Multiple task windows:** 📝
- **Window switching:** 📝
- **Window titles:** 📝
- **No cross-task leakage:** 📝

#### Session Management

- **Detach/reattach:** 📝
- **Session persistence:** 📝
- **State preservation:** 📝

#### Cleanup and Exit

- **Graceful exit:** 📝
- **Pane cleanup:** 📝
- **Session cleanup:** 📝

#### Known Issues and Workarounds

**(No issues documented yet)**

- **Issue:** (Description)
  - **Status:** (Open/In Progress/Fixed)
  - **Workaround:** (If available)
  - **Related:** (Issue tracker reference)

#### Notes

- Most mature and widely available multiplexer
- Stable CLI interface across versions (2.x+)
- macOS: Homebrew tmux uses system `login` shell; `-c` sets cwd per pane
- Windows: Must use within WSL; native Windows console not supported
- Uses window/pane IDs, names, and titles for addressability
- Exit codes reflect success; parse output with `display -p` for IDs

---

### GNU Screen (Linux, macOS, BSD)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- BSD: 📝

**Prerequisites:**

- GNU Screen (any recent version)
- Installation via package manager: `apt install screen` (Debian/Ubuntu), `brew install screen` (macOS), `pkg install screen` (BSD)
- Optional: `.screenrc` for customization

**How it works:**

- Uses `screen` CLI with `-X` command interface for automation
- Sessions (server processes) with multiple windows and regions (splits)
- Agent Harbor uses Screen's `layout` command to create named workspaces per task
- Commands injected via `stuff` command or started directly with `screen` command
- Working directory managed via `bash -lc 'cd /path && command'` pattern

See [GNU-Screen.md](GNU-Screen.md) for detailed configuration and usage.

#### Basic TUI Launch

- **Outside session:** 📝
- **Inside session:** 📝
- **Auto-detection:** 📝

#### Task Layout Creation

- **Editor pane creation:** 📝
- **Agent pane creation:** 📝
- **Pane sizing:** 📝
- **Pane titles:** 📝

#### Multi-Task Management

- **Multiple task windows:** 📝
- **Window switching:** 📝
- **Window titles:** 📝

#### Session Management

- **Detach/reattach:** 📝
- **Session persistence:** 📝

#### Cleanup and Exit

- **Graceful exit:** 📝
- **Window cleanup:** 📝

#### Known Issues and Workarounds

**(No issues documented yet)**

- **Issue:** (Description)
  - **Status:** (Open/In Progress/Fixed)
  - **Workaround:** (If available)
  - **Related:** (Issue tracker reference)

#### Notes

- Screen uses layouts differently than tmux; may affect pane splitting behavior
- GPL-licensed; packaged on most Unix-like systems
- Uses `split` (horizontal) and `split -v` (vertical) for regions
- Windows addressable by number or title; regions via `focus` commands
- Session name accessed via `$STY` environment variable
- Escaping rules in `stuff` command: backslashes (\\), dollar signs (\$), single quotes ('\''）
- Commands wrapped in `bash -lc` for proper environment loading

---

### Zellij (Linux, macOS, BSD)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- BSD: 📝
- Windows: 📝 (usually via WSL)

**Prerequisites:**

- Zellij 0.43.1 or later recommended
- Installation: Open source (MIT), available via package managers or from releases
- Configuration directory: `~/.config/zellij` (KDL `config.kdl` plus `layouts/`)

**How it works:**

- Uses `zellij` CLI with subcommands: `--session`, `--layout`, `list-sessions`, `attach`
- `zellij run` for runtime pane creation
- `zellij action` for pane/tab control operations
- KDL-based layouts define panes with `command`, `args`, and `cwd`
- Sessions named `ah-<TASK_ID>` for task isolation
- Input via `zellij action write-chars` or `write` commands

See [Zellij.md](Zellij.md) for detailed configuration and usage.

#### Basic TUI Launch

- **Outside session:** 📝
- **Inside session:** 📝
- **Auto-detection:** 📝

#### Task Layout Creation

- **Editor pane creation:** 📝
- **Agent pane creation:** 📝
- **Pane sizing:** 📝
- **Pane titles:** 📝

#### Multi-Task Management

- **Multiple task tabs:** 📝
- **Tab switching:** 📝
- **Tab titles:** 📝

#### Session Management

- **Detach/reattach:** 📝
- **Session persistence:** 📝

#### Cleanup and Exit

- **Graceful exit:** 📝
- **Session cleanup:** 📝

#### Known Issues and Workarounds

- **Issue:** Implementation does not support `focus_pane()` or `list_panes()` (returns `NotAvailable`)
  - **Status:** Known limitation (by design)
  - **Workaround:** Use Zellij's native keyboard shortcuts for pane navigation
  - **Related:** (Issue tracker reference if applicable)

- **Issue:** (Additional issues to be filled)
  - **Status:** (Open/In Progress/Fixed)
  - **Workaround:** (If available)

#### Notes

- Zellij uses CLI-based integration (`zellij run`, `zellij action`)
- No KDL layout support in current implementation
- Modern multiplexer with active development
- Multiple named tabs per session; addressable by index or name
- Panes primarily addressed by focus (some actions accept pane IDs)
- Sessions by name (`ah-<TASK_ID>`), tabs by index/name
- Reattach with `zellij attach ah-<TASK_ID>`
- Within a session: `zellij action go-to-tab[‑name]` and `move-focus`
- Prefer non-interactive commands over scripted keystrokes

---

### Kitty (Linux, macOS)

**Overall Status:** ⚠️ Working on Linux, has issues on macOS

**Platform Support:**

- Linux: ✅ Works well
- macOS: ⚠️ Has known issues (see below)

**Prerequisites:**

Kitty requires remote control configuration in `~/.config/kitty/kitty.conf`:

```conf
# Agent Harbor Remote Control Setup
allow_remote_control yes
listen_on unix:/tmp/kitty-ah.sock
enabled_layouts splits
```

**Configuration breakdown:**

- `allow_remote_control yes` - Enables remote control (required for all `kitty @` commands)
- `listen_on unix:/tmp/kitty-ah.sock` - Creates UNIX socket for external control (automatically created/removed by Kitty)
- `enabled_layouts splits` - Enables flexible split layout management for AH TUI

**Connection methods:**

- **From within Kitty windows:** Commands work without `--to` flag (use stdio/environment)
- **From external scripts/terminals:** Must use `--to unix:/tmp/kitty-ah.sock` to connect to socket
- **Alternative:** Set `export KITTY_LISTEN_ON=unix:/tmp/kitty-ah.sock` to avoid `--to` flag

After configuration changes, restart Kitty or reload config with `Ctrl+Shift+F5` (or `Cmd+Shift+F5` on macOS).

See [Kitty.md](Kitty.md) for detailed configuration and usage.

#### Basic TUI Launch

- **Outside session:** 🚫 Not Supported (Kitty is a terminal emulator, not a multiplexer)
- **Inside session:** 🚫 Not Supported (Kitty is a terminal emulator, not a multiplexer)
- **Auto-detection:** ✅ Working

#### Task Layout Creation

- **Editor pane creation:** ✅ Working
- **Agent pane creation:** ✅ Working
- **Pane sizing:** 🚫 Not Supported (Kitty doesn't support custom pane sizing via remote control)
- **Pane titles:** ⚠️ Partial (initial title correct, subsequent split titles incorrect)

#### Multi-Task Management

- **Multiple task windows:** ✅ Working (new windows/tabs created for multiple agents)
- **Window switching:** 📝 Not Tested

#### Session Management

- **Tab management:** 🚫 Not Supported (Kitty is a terminal emulator, not a multiplexer - no session concept)

#### Cleanup and Exit

- **Graceful exit:** ✅ Working

#### Known Issues and Workarounds

- **Issue:** Pane titles display incorrectly after split creation
  - **Symptom:** When creating a new tab, the initial pane has the correct title. However, when a second pane is created via split (for the agent), the title becomes incorrect.
  - **Status:** Open
  - **Workaround:** None available
  - **Related:** (Issue tracker reference TBD)

- **Issue:** Task launch fails on macOS (critical)
  - **Symptom:** When launching a new task on macOS, the task fails to launch correctly. This only occurs on macOS, Linux works fine.
  - **Status:** Open - Needs investigation
  - **Workaround:** None available - investigation in progress
  - **Related:** Platform-specific behavior difference between Linux and macOS Kitty implementations (Issue tracker reference TBD)

- **Issue:** Kitty doesn't support custom pane sizing
  - **Status:** Known limitation (Kitty remote control API restriction)
  - **Workaround:** Use default splits layout sizing
  - **Related:** Kitty API limitation

#### Notes

- Kitty is a **terminal emulator**, not a multiplexer - session management features are not applicable
- Works well on Linux with proper configuration
- macOS support is problematic and needs investigation
- Requires specific configuration file setup before use
- Uses `kitty @` remote control interface over UNIX socket
- Commands from within Kitty don't need socket specification
- External scripts must connect to socket via `--to` flag or `KITTY_LISTEN_ON` environment variable

---

### WezTerm (Linux, macOS, Windows)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- Windows: 📝
- BSD: 📝 (FreeBSD, NetBSD also supported)

**Prerequisites:**

WezTerm works out-of-the-box, but optimal configuration recommended at `~/.config/wezterm/wezterm.lua` (or `%APPDATA%\wezterm\wezterm.lua` on Windows):

```lua
local wezterm = require 'wezterm'
local config = {}

-- Enable CLI access (default: true, explicit for clarity)
config.enable_cli = true

-- Increase scrollback for log monitoring
config.scrollback_lines = 10000

-- Disable confirmation dialogs for automation
config.skip_close_confirmation_for_processes_named = {
  'bash', 'sh', 'zsh', 'fish', 'tmux', 'nvim', 'vim'
}

-- Set default workspace for task isolation
config.default_workspace = "main"

return config
```

**How it works:**

- Uses `wezterm cli` subcommands for multiplexer control
- `split-pane`, `activate-pane-direction`, `activate-pane`, `activate-tab`, `activate` for navigation
- `send-text` for key injection (literal bytes or `--no-paste` for typing simulation)
- `spawn` for creating windows/panes with commands
- Window, Tab, Pane IDs exposed via `wezterm cli list --format json`
- Workspaces for namespace isolation
- Lua API available for advanced scripting
- CLI works immediately without socket setup - commands run directly against GUI process

**Minimum version:** 20230408 or later for stable pane activation semantics.

See [WezTerm.md](WezTerm.md) for detailed configuration and usage.

#### Basic TUI Launch

- **Outside session:** 📝
- **Inside session:** 📝
- **Auto-detection:** 📝

#### Task Layout Creation

- **Editor pane creation:** 📝
- **Agent pane creation:** 📝
- **Pane sizing:** 📝
- **Pane titles:** 📝

#### Multi-Task Management

- **Multiple task tabs:** 📝
- **Tab switching:** 📝
- **Tab titles:** 📝

#### Session Management

- **Window management:** 📝
- **State persistence:** 📝

#### Cleanup and Exit

- **Graceful exit:** 📝
- **Pane cleanup:** 📝

#### Known Issues and Workarounds

**(No issues documented yet)**

- **Issue:** (Description)
  - **Status:** (Open/In Progress/Fixed)
  - **Workaround:** (If available)
  - **Related:** (Issue tracker reference)

#### Notes

- One of the few multiplexers with native Windows support
- Uses CLI commands for pane/tab management
- GPU-accelerated terminal emulator with built-in multiplexer
- MIT-licensed; cross-platform (Linux, macOS, Windows, FreeBSD, NetBSD)
- Supports tabs, workspaces, and embedded multiplexer
- CLI operations work without additional socket configuration
- Titles set via OSC 2 or `set-tab-title`/`set-window-title` commands
- Secondary control via Lua scripting in `wezterm.lua`
- Tested on Linux, macOS, Windows for focus logic and pane activation
- Discovery: `command -v wezterm` (POSIX) / `where wezterm` (Windows)

---

### iTerm2 (macOS)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- macOS: 📝

**Prerequisites:**

- iTerm2 installed from <https://iterm2.com>
- macOS Accessibility permissions for iTerm2 (required for automation)
- No additional configuration required for basic operation

**How it works:**

- **Primary interface:** AppleScript/JXA automation (built-in)
- **Alternative:** Official Python API (runs inside iTerm2 environment)
- AppleScript commands: `create window`, `create tab`, `split vertically/horizontally`
- Commands executed via `write text` on target sessions
- Session addressability via iteration of windows/tabs/sessions
- Focus via `select` (sessions) and `activate` (app)
- Python API offers richer control for advanced scenarios

**AppleScript example:**

```applescript
tell application "iTerm"
    activate
    set newwin to (create window with default profile)
    tell current session of newwin
        write text "nvim ."
    end tell
    tell current tab of newwin
        set rightPane to (split vertically with default profile)
        tell rightPane
            write text "ah tui --follow taskId"
        end tell
    end tell
end tell
```

See [iTerm2.md](iTerm2.md) for detailed configuration and usage.

#### Basic TUI Launch

- **Outside session:** 📝
- **Inside session:** 📝
- **Auto-detection:** 📝

#### Task Layout Creation

- **Editor pane creation:** 📝
- **Agent pane creation:** 📝
- **Pane sizing:** 📝
- **Pane titles:** 📝

#### Multi-Task Management

- **Multiple task windows:** 📝
- **Window switching:** 📝
- **Window titles:** 📝

#### Session Management

- **Tab management:** 📝
- **Session restoration:** 📝

#### Cleanup and Exit

- **Graceful exit:** 📝
- **Window cleanup:** 📝

#### Known Issues and Workarounds

**(No issues documented yet)**

- **Issue:** (Description)
  - **Status:** (Open/In Progress/Fixed)
  - **Workaround:** (If available)
  - **Related:** (Issue tracker reference)

#### Notes

- Uses AppleScript for programmatic control
- Most mature macOS terminal emulator
- macOS-only (requires Accessibility permissions)
- AppleScript/JXA available by default - see "Scripting" section in docs
- Python API: install iTerm2 Python runtime; scripts launched from iTerm2
- Python API supports sessions, splits, and keystrokes with granular control
- Maintain window/tab titles like `ah-task-<id>` for task identification
- Some APIs may vary across major versions; test on installed build

---

### Ghostty (Linux, macOS)

**Overall Status:** � Not Implemented (Draft spec only)

**Platform Support:**

- Linux: �
- macOS: �

**Prerequisites:**

- (To be documented as automation APIs stabilize)

**How it works:**

- (Tabs/splits roadmap in progress)
- (AppleScript/JXA minimal control currently)
- (CLI evolving)

**Note:** Ghostty is under active development. Automation hooks are not yet stable. For robust automation today, prefer tmux, WezTerm, or Kitty.

See [Ghostty.md](Ghostty.md) for current status.

#### Basic TUI Launch

- **Outside session:** 📝
- **Inside session:** 📝
- **Auto-detection:** 📝

#### Task Layout Creation

- **Editor pane creation:** 📝
- **Agent pane creation:** 📝
- **Pane sizing:** 📝
- **Pane titles:** 📝

#### Multi-Task Management

- **Multiple task windows:** 📝
- **Window switching:** 📝

#### Session Management

- **Window management:** 📝

#### Cleanup and Exit

- **Graceful exit:** 📝

#### Known Issues and Workarounds

**(No issues documented yet)**

- **Issue:** (Description)
  - **Status:** (Open/In Progress/Fixed)
  - **Workaround:** (If available)
  - **Related:** (Issue tracker reference)

#### Notes

- Relatively new terminal emulator, APIs may evolve
- Tabs/splits support roadmap in progress
- AppleScript/JXA minimal control currently available
- CLI under active development
- Not recommended for production automation at this time
- Check specification document for updates as features stabilize

---

### Tilix (Linux)

**Overall Status:** ✅ Working (with known limitations)

**Platform Support:**

- Linux: ✅ (Linux-only by design)

**Prerequisites:**

- Tilix 1.9.6 or later
- GTK+ dependencies
- Installation via distro package managers
- Linux environment (Wayland or X11)

**How it works:**

- Uses `tilix` CLI with `--action` commands for layout management
- Session layout definitions via JSON files (optional)
- Commands specified at pane creation time via `--command` parameter
- Working directory set with `--working-directory`
- D-Bus methods available but not used in current implementation
- Actions: `session-add-right`, `session-add-down`, `app-new-session`, `app-new-window`

**Example:**

```bash
tilix --title="ah-task-123" --command="bash -lc 'nvim .'" &
sleep 0.3
tilix --action=session-add-right --command="bash -lc 'ah tui --follow 123'"
```

See [Tilix.md](Tilix.md) for detailed configuration and usage.

#### Basic TUI Launch

- **Outside session:** 🚫 Not Supported (Tilix is a terminal emulator, not a multiplexer)
- **Inside session:** 🚫 Not Supported (Tilix is a terminal emulator, not a multiplexer)
- **Auto-detection:** ✅ Working

#### Task Layout Creation

- **Editor pane creation:** ✅ Working
- **Agent pane creation:** ✅ Working
- **Pane sizing:** ✅ Working (default sizing works fine for what Tilix provides)
- **Pane titles:** ❌ Broken (pane titles do not work correctly)

#### Multi-Task Management

- **Multiple task windows:** ✅ Working (new windows created for multiple agents)
- **Window switching:** 📝 Not Tested

#### Session Management

- **Session management:** 🚫 Not Supported (Tilix is a terminal emulator, not a multiplexer - no session concept)

#### Cleanup and Exit

- **Graceful exit:** ✅ Working

#### Known Issues and Workarounds

- **Issue:** Pane titles do not display correctly
  - **Status:** Open
  - **Workaround:** None available
  - **Related:** (Issue tracker reference TBD)

- **Issue:** Focus does not switch correctly when launching new tasks
  - **Status:** Open
  - **Workaround:** Manually switch focus to the newly created task window
  - **Related:** (Issue tracker reference TBD)

- **Issue:** Limited CLI capabilities - `run_command()`, `send_text()`, `focus_window()`, `focus_pane()`, `list_windows()`, `list_panes()` return `NotAvailable`
  - **Status:** Known limitation (CLI restrictions)
  - **Workaround:** Commands must be specified at pane creation time using `--command` parameter
  - **Related:** Implementation design decision

#### Notes

- Tilix is a **terminal emulator**, not a multiplexer - session management features are not applicable
- Linux-only tiling terminal emulator (GTK-based)
- Uses `--action` CLI commands for layout management
- No D-Bus dependency in current implementation
- Works well for basic task creation and layout, but lacks advanced multiplexer features
- Wayland vs X11 affects global hotkeys; CLI works on both
- No built-in send-keys support; rely on program's non-interactive flags
- Window titles managed via window manager; no robust CLI for "focus by title"
- Session files (JSON) can define terminals, commands, titles for reusable layouts
- Open source; available via standard distribution package managers

---

### Windows Terminal (Windows)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Windows: 📝 (Windows 10/11 required)

**Prerequisites:**

- Windows Terminal installed (Microsoft Store / winget)
- Windows 10 or Windows 11
- No additional configuration required

**How it works:**

- Uses `wt.exe` command-line interface
- Subcommands: `new-tab`, `split-pane`, `focus-tab`, `move-focus`
- Pane sizing and targeting via `-w <window-id>`
- Titles per tab via `--title` flag
- Commands specified after subcommand, e.g., `powershell -NoExit -Command "..."`
- Focus control: `focus-tab -t <index>`, `move-focus <direction>`
- No native send-keys support; interact via shell commands

**Example:**

```cmd
wt -w 0 new-tab --title "ah-task-123" powershell -NoExit -Command "nvim ." ; ^
split-pane -H powershell -NoExit -Command "ah tui --follow 123" ; ^
move-focus left ; split-pane -V powershell -NoExit -Command "ah session logs 123 -f"
```

See [Windows-Terminal.md](Windows-Terminal.md) for detailed configuration and usage.

#### Basic TUI Launch

- **Outside session:** 📝
- **Inside session:** 📝
- **Auto-detection:** 📝

#### Task Layout Creation

- **Editor pane creation:** 📝
- **Agent pane creation:** 📝
- **Pane sizing:** 📝
- **Pane titles:** 📝

#### Multi-Task Management

- **Multiple task tabs:** 📝
- **Tab switching:** 📝

#### Session Management

- **Tab management:** 📝

#### Cleanup and Exit

- **Graceful exit:** 📝

#### Known Issues and Workarounds

**(No issues documented yet)**

- **Issue:** (Description)
  - **Status:** (Open/In Progress/Fixed)
  - **Workaround:** (If available)
  - **Related:** (Issue tracker reference)

#### Notes

- Modern Windows 10/11 terminal
- Uses `wt.exe` command-line interface
- Command-line only; no JSON-RPC interface
- Exit codes propagated from `wt`
- Use caret (`^`) to escape line continuations in batch files
- PowerShell uses `;` to separate `wt` subcommands
- Use `-NoExit` to keep pane open after command runs
- Window targeting via `-w <window-id>` from prior launch
- Detect via `wt --version` or package version
- Windows-only; not available on other platforms

---

### Neovim (Cross-Platform)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- Windows: 📝

**Prerequisites:**

- Neovim 0.5+ required (0.9+ recommended for stable APIs)
- Built-in terminal support (`:terminal` command)
- No additional configuration required for basic operation

**How it works:**

- Uses built-in terminal buffers (`:terminal` command)
- Lua API: `vim.fn.termopen()` for programmatic control
- Send keys/text: `vim.fn.chansend()` to terminal job channel
- Terminal job channel ID: `vim.b.terminal_job_id`
- Window splits: `:vsplit`, `:split`, `<C-w>` navigation commands
- Focus/activate: Standard Neovim window commands
- **RPC interface:** `nvim --headless --listen /tmp/nvim.sock` starts RPC server
- External control via `nvim --server /tmp/nvim.sock --remote-send` or msgpack-rpc clients

**Example (Lua):**

```lua
local task_id = "123"
vim.cmd("tabnew")
vim.cmd("file ah-task-" .. task_id)
vim.cmd("vsplit")
vim.cmd("terminal ah tui --follow " .. task_id)
vim.cmd("wincmd h")
vim.cmd("split")
vim.cmd("terminal ah session logs " .. task_id .. " -f")
```

See [Vim.md](Vim.md) for detailed configuration and usage (covers both Vim and Neovim).

#### Basic TUI Launch

- **Outside Neovim:** 📝
- **Inside Neovim:** 📝
- **Auto-detection:** 📝

#### Task Layout Creation

- **Editor buffer creation:** 📝
- **Agent terminal buffer:** 📝
- **Split sizing:** 📝
- **Buffer titles:** 📝

#### Multi-Task Management

- **Multiple task buffers:** 📝
- **Buffer switching:** 📝

#### Session Management

- **Session persistence:** 📝

#### Cleanup and Exit

- **Graceful exit:** 📝
- **Buffer cleanup:** 📝

#### Known Issues and Workarounds

**(No issues documented yet)**

- **Issue:** (Description)
  - **Status:** (Open/In Progress/Fixed)
  - **Workaround:** (If available)
  - **Related:** (Issue tracker reference)

#### Notes

- Uses Neovim RPC interface for programmatic control
- Terminal buffers (`:terminal` command)
- Cross-platform support (Linux, macOS, Windows)
- Lua and Vimscript APIs available
- `termopen()` for programmatic terminal creation
- `chansend()` for sending input to terminal job channels
- Window splits via `:vsplit`, `:split`, `<C-w>` commands
- RPC server mode: `nvim --headless --listen <socket>`
- External control via msgpack-rpc clients or `--remote-send`
- Tab/buffer naming for task identification: `ah-task-<id>`
- Terminal support requires Neovim 0.5+, recommended 0.9+
- More mature terminal support than Vim

---

### Vim (Cross-Platform)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- Windows: 📝

**Prerequisites:**

- Vim 8.1+ required (for `:terminal` support)
- Verify via `:echo has('terminal')` (needs 8.0+)
- Built-in terminal buffer support
- Optional: `+clientserver` builds for X11/Windows remote control

**How it works:**

- Uses built-in terminal buffers (`:terminal` command, since Vim 8.0)
- Send keys/text: `term_sendkeys(bufnr, "text\<CR>")`
- Window splits: `:vsplit`, `:split`, `<C-w>` navigation commands
- Focus/activate: Standard Vim window commands
- **Remote control:** `--servername` and `--remote` (requires `+clientserver` on X11/Windows)
- Commands: `:terminal {cmd}` launches PTY running `{cmd}`

**Example (Vimscript):**

```vim
let task_id = '123'
execute 'tabnew'
execute 'file ah-task-' . task_id
execute 'vsplit'
execute 'terminal ah tui --follow ' . task_id
execute 'wincmd h'
execute 'split'
execute 'terminal ah session logs ' . task_id . ' -f'
```

See [Vim.md](Vim.md) for detailed configuration and usage (covers both Vim and Neovim).

#### Basic TUI Launch

- **Outside Vim:** 📝
- **Inside Vim:** 📝
- **Auto-detection:** 📝

#### Task Layout Creation

- **Editor buffer creation:** 📝
- **Agent terminal buffer:** 📝
- **Split sizing:** 📝

#### Multi-Task Management

- **Multiple task buffers:** 📝
- **Buffer switching:** 📝

#### Session Management

- **Session persistence:** 📝

#### Cleanup and Exit

- **Graceful exit:** 📝
- **Buffer cleanup:** 📝

#### Known Issues and Workarounds

- **Issue:** Requires Vim 8.1+ for terminal buffer support
  - **Status:** Known requirement
  - **Workaround:** Upgrade to Vim 8.1 or later
  - **Related:** (Issue tracker reference if applicable)

- **Issue:** Limited capabilities compared to Neovim
  - **Status:** Known limitation
  - **Workaround:** Consider using Neovim for better terminal support
  - **Related:** (Additional context)

#### Notes

- Terminal support less mature than Neovim
- Requires Vim 8.0+ for `:terminal` command (8.1+ recommended)
- Cross-platform support (Linux, macOS, Windows)
- `term_sendkeys()` for sending input to terminal buffers
- Window splits via `:vsplit`, `:split`, `<C-w>` commands
- Remote control requires `+clientserver` builds (X11/Windows)
- `--servername` and `--remote` for external control
- Tab/buffer naming for task identification
- Terminal buffers run PTY with specified command
- Windows: Terminal buffers supported, use PowerShell commands as needed
- Consider Neovim for more robust terminal support and better APIs

---

### Emacs (Cross-Platform)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- Windows: 📝

**Prerequisites:**

- GNU Emacs with `vterm` package installed (recommended for robust terminal support)
- libvterm library required for `vterm` package
- Alternative: built-in `ansi-term` (less robust)
- Emacs daemon mode recommended: `emacs --daemon`

**How it works:**

- **Primary interface:** `vterm` package (PTY with libvterm backend)
- **Alternative:** Built-in `ansi-term` or `term` modes
- Window splits: `split-window-right`, `split-window-below`
- Tabs: `tab-bar` or perspective packages
- Send keys/text: `vterm-send-string`, `vterm-send-key`
- Terminal launch: `(vterm)`, then `(vterm-send-string "cmd")` and `(vterm-send-return)`
- Focus/activate: Standard Emacs window focus commands
- **Remote control:** Emacs daemon with `emacsclient -c` or `emacsclient -e "(elisp code)"`

**Example (Elisp):**

```elisp
(defun ah-open-task (task-id)
  "Open AH layout for TASK-ID with TUI and logs in vterms."
  (interactive "sTask ID: ")
  (let ((title (format "ah-task-%s" task-id)))
    (tab-new)
    (rename-buffer title)
    (delete-other-windows)
    (split-window-right)
    (other-window 1)
    (vterm)
    (vterm-send-string (format "ah tui --follow %s" task-id))
    (vterm-send-return)
    (other-window -1)
    (split-window-below)
    (other-window 1)
    (vterm)
    (vterm-send-string (format "ah session logs %s -f" task-id))
    (vterm-send-return)))
```

See [Emacs.md](Emacs.md) for detailed configuration and usage.

#### Basic TUI Launch

- **Outside Emacs:** 📝
- **Inside Emacs:** 📝
- **Auto-detection:** 📝

#### Task Layout Creation

- **Editor buffer creation:** 📝
- **Agent terminal buffer:** 📝
- **Window splitting:** 📝

#### Multi-Task Management

- **Multiple task buffers:** 📝
- **Buffer switching:** 📝

#### Session Management

- **Session persistence:** 📝

#### Cleanup and Exit

- **Graceful exit:** 📝
- **Buffer cleanup:** 📝

#### Known Issues and Workarounds

**(No issues documented yet)**

- **Issue:** (Description)
  - **Status:** (Open/In Progress/Fixed)
  - **Workaround:** (If available)
  - **Related:** (Issue tracker reference)

#### Notes

- Uses Emacs server/client architecture
- Supports term, ansi-term, and vterm modes
- `vterm` package recommended for robust PTY with libvterm
- Cross-platform support (Linux, macOS, Windows)
- Elisp API for window splits and terminal control
- `vterm-send-string` and `vterm-send-key` for input injection
- Tab management via `tab-bar` or perspective packages
- Daemon mode: Start with `emacs --daemon`, attach with `emacsclient -c`
- External control via `emacsclient -e "(elisp-code)"`
- Tab/buffer naming for task identification: `ah-task-<id>`
- Switch tabs via `tab-bar-switch-to-tab` or buffer selection
- macOS: May require Accessibility permissions for external OS automation (not needed for internal vterm)
- Ensure `vterm` package and libvterm library installed for best experience

---

## Common Issues Across Multiplexers

### Issue: [Generic Issue Name]

**Affects:** (List of multiplexers)

**Symptom:** (Description of the problem)

**Root Cause:** (Technical explanation)

**Workaround:** (If available)

**Status:** (Open/In Progress/Fixed)

**Related Issues:** (Issue tracker references)

---

### Issue: [Another Generic Issue]

(Repeat structure above)

---

## Platform-Specific Considerations

### Linux

- (General Linux observations)
- (Common issues)
- (Recommended multiplexers for Linux)

### macOS

- (General macOS observations)
- (Common issues)
- (Recommended multiplexers for macOS)

### Windows

- (General Windows observations)
- (Common issues)
- (Recommended multiplexers for Windows)

### BSD

- (General BSD observations)
- (Common issues)
- (Recommended multiplexers for BSD)

---

## Performance Observations

### Startup Time

| Multiplexer      | Avg Launch Time | Notes |
| ---------------- | --------------- | ----- |
| tmux             | (To be filled)  |       |
| GNU Screen       | (To be filled)  |       |
| Zellij           | (To be filled)  |       |
| Kitty            | (To be filled)  |       |
| WezTerm          | (To be filled)  |       |
| iTerm2           | (To be filled)  |       |
| Ghostty          | (To be filled)  |       |
| Tilix            | (To be filled)  |       |
| Windows Terminal | (To be filled)  |       |
| Neovim           | (To be filled)  |       |
| Vim              | (To be filled)  |       |
| Emacs            | (To be filled)  |       |

### Resource Usage

| Multiplexer | Memory Usage   | CPU Usage      | Notes |
| ----------- | -------------- | -------------- | ----- |
| tmux        | (To be filled) | (To be filled) |       |
| GNU Screen  | (To be filled) | (To be filled) |       |
| (etc.)      |                |                |       |

---

## Recommendations

### For Development

**Best Choice:** (Recommendation based on testing)

**Reasons:**

- (Stability, features, developer experience)

### For Production

**Best Choice:** (Recommendation)

**Reasons:**

- (Stability, performance, support)

### For CI/CD

**Best Choice:** (Recommendation)

**Reasons:**

- (Scriptability, reliability, speed)

---

## Testing History

### Latest Test Run

**Date:** (YYYY-MM-DD)

**Tester:** (Name)

**Environment:**

- OS: (Linux/macOS/Windows/BSD)
- Version: (OS version)
- Agent Harbor Version: (version or commit hash)

**Multiplexers Tested:**

- (List with versions)

**Summary:**

- (High-level findings)

**Detailed Results:**

- (Link to test log or detailed results document)

---

## Appendix: Testing Scripts

### Manual Testing Script

```bash
#!/usr/bin/env bash
# Manual testing script for multiplexer TUI integration
# Usage: ./test-mux-tui.sh <multiplexer-name>

# (Script to be filled)
```

### Automated Testing Integration

(References to `crates/ah-mux/tests/integration_tests.rs` and `just test-multiplexers`)

---

## Changelog

### 2026-01-05

- Initial document creation with skeleton structure
- Added per-multiplexer sections for all 12 supported backends
- Added testing checklist and behavior matrix
- Updated Tilix section with working status and known limitations
- Updated Kitty section with Linux/macOS differences and configuration requirements
- Added comprehensive prerequisite and configuration information for all multiplexers:
  - tmux: CLI interface, session management, working directory control
  - GNU Screen: Layout system, `-X` command interface, escaping rules
  - Zellij: KDL layouts, CLI-based integration, session naming
  - WezTerm: Configuration options, CLI commands, workspace isolation
  - iTerm2: AppleScript automation, Python API, Accessibility permissions
  - Ghostty: Draft status, APIs under development
  - Tilix: GTK dependencies, action commands, session layouts
  - Windows Terminal: `wt.exe` CLI, Windows 10/11 requirements
  - Neovim: RPC interface, terminal buffers, Lua API
  - Vim: Terminal support (8.1+), clientserver builds, Vimscript
  - Emacs: vterm package, daemon mode, Elisp API
- Added platform support details and cross-platform notes for each multiplexer
- Added "How it works" sections explaining control mechanisms
- Added example code snippets for each multiplexer
- Added references to detailed specification documents

### (Future entries as testing progresses)

---

## Contributors

- Emil Ivanichkov (@emilivanichkov) - Initial document structure
- (Additional contributors as testing progresses)
