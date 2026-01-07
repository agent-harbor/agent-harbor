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
   - [ ] Launch TUI outside any multiplexer session: `ah tui --multiplexer <type>`
   - [ ] Launch TUI inside existing multiplexer session: `ah tui --multiplexer <type>`
   - [ ] Launch TUI with auto-detection: `ah tui` (inside and outside sessions)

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

- (Platform-specific observations, performance notes, etc.)

---

### GNU Screen (Linux, macOS, BSD)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- BSD: 📝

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
- (Additional observations)

---

### Zellij (Linux, macOS, BSD)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- BSD: 📝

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
- (Additional observations)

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
- (Additional platform-specific observations)

---

### iTerm2 (macOS)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- macOS: 📝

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
- (Additional observations)

---

### Ghostty (Linux, macOS)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝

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
- (Additional observations)

---

### Tilix (Linux)

**Overall Status:** ✅ Working (with known limitations)

**Platform Support:**

- Linux: ✅ (Linux-only by design)

**Prerequisites:**

- GTK+ dependencies
- Linux environment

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
- Linux-only tiling terminal emulator
- Uses `--action` CLI commands for layout management
- No D-Bus dependency in current implementation
- Works well for basic task creation and layout, but lacks advanced multiplexer features

---

### Windows Terminal (Windows)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Windows: 📝

**Prerequisites:**

- Windows 10/11
- (Document specific requirements)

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
- (Additional observations)

---

### Neovim (Cross-Platform)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- Windows: 📝

**Prerequisites:**

- Neovim 0.5+ required
- RPC interface setup
- (Document specifics)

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
- (Additional observations)

---

### Vim (Cross-Platform)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- Windows: 📝

**Prerequisites:**

- Vim 8.1+ required (for `:terminal` support)
- (Document specifics)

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
- (Additional observations)

---

### Emacs (Cross-Platform)

**Overall Status:** 📝 Not Tested

**Platform Support:**

- Linux: 📝
- macOS: 📝
- Windows: 📝

**Prerequisites:**

- Emacs server must be running
- (Document server setup)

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
- (Additional observations)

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

### (Future entries as testing progresses)

---

## Contributors

- Emil Ivanichkov (@emilivanichkov) - Initial document structure
- (Additional contributors as testing progresses)
