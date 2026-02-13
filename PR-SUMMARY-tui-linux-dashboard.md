# `tui-linux-dashboard` — Full Linux TUI Dashboard + Multi-Platform Foundations

**670 commits** | **954 files changed** | **+55,906 / -7,460 lines**

## Summary

This branch builds out the complete Linux TUI dashboard experience for Agent Harbor — from the initial tmux integration through arena mode, multi-repository support, session viewing, and extensive bug fixes. It also includes cross-platform groundwork (Windows, packaging, Electron) and WebUI enhancements.

## Major Feature Areas

### TUI Dashboard & Core UX (~165 commits)
- tmux-based dashboard with split panes, task focus, and agent session viewers
- Arena mode: dual-agent PvP with opponent picker, force-collapse, winner selection, token estimation
- Draft card workflow: task entry, agent selector, repository/branch picker
- Session viewer with frame scrollback for cursor-addressed TUI agents (Codex, Claude Code)
- Filter bar with clickable status/repo/creator buttons
- Scrollable task list, search, keyboard shortcuts, settings dialog
- Mouse support: hit zones, click handling, drag-select (copy-selection-no-clear)
- Paste support: bracketed paste, tmux `\r` → `\n` normalization, Alt+Enter newline
- Idle/active detection: moved from TUI heuristics → upstream ACP bridge + PTY classifier
- Periodic full redraw to clear terminal drift artifacts
- Cursor visibility fix for TUI agent sessions (frame scrollback offset)

### Multi-Repository Support (~25 commits)
- Repository registry with filesystem discovery and caching
- Branch management (create, list, select) with Git integration
- TUI repository selector modal and draft card branch picker
- CLI `ah repo` subcommands for add/remove/list/branch operations
- Database schema: `repository_catalog` and `branch_catalog` tables

### Agent Integration (~30 commits)
- ACP bridge status classifier (6 classification sites kept in sync)
- PTY status classifier for native agent terminal patterns
- Claude Code auth symlink handling, Codex overscroll fix
- Agent death logging (tracing calls in all 3 death paths)
- Env var leakage fix (AH_TASK_MANAGER_SOCKET/AH_SESSION_ID)
- tmux safety: no `extended-keys on`, BackTab support, bracketed paste

### Workspace Isolation (~15 commits)
- `ah agent workspace prepare` command with JSON output
- In-place, cow-overlay, and worktree working copy modes
- ZFS privileged operation delegation to daemon
- Task branch creation during workspace preparation

### Packaging & Distribution (~49 commits)
- Linux: APT/YUM repos, curl-pipe-bash installer, Nix bundler, Docker multi-arch
- macOS: DMG assembly, app bundle, code signing infrastructure
- Windows: WinFSP AgentFS, Electron package build, compilation fixes
- CI/CD release pipeline, Homebrew formula, shell completions

### WebUI (~46 commits)
- Embedded CSR static files via rust-embed + `ah webui` subcommand
- Playwright E2E test suite (22+ spec files)
- Strict TypeScript checking, ESLint fixes
- Visual regression, performance, and API contract tests

### Electron App (~19 commits)
- Playwright-driven testing with `_electron` module
- Browser automation manager for cloud auth flows

### Command Trace E2E (~9 commits)
- Shim injection, fork forwarding, auto-propagation tests
- Passthrough recorder with backlog verification

### Testing & Quality (~80+ commits)
- Proptest property-based testing with regression seeds
- Arena state machine fuzz tests
- PTY-level integration test for crossterm event reader
- Snapshot tests for agent activity rendering
- Unicode width correctness across rendering pipeline
- nextest timeout configuration, port allocator race fixes

## Key Bug Fixes
- Dashboard SIGABRT on shutdown (swap_buffers instead of clear)
- Overscroll in session viewer and Codex agent panes
- Filter bar off-by-one causing garbled toolbar on wide terminals
- ESC interrupt not working (required SHIFT modifier removal)
- Shift+Enter not inserting newlines in tmux (added Alt+Enter universal binding)
- Cursor invisible in TUI agent sessions (frame scrollback offset missing)
- Click targets misaligned due to byte-index vs unicode-width rendering
- Token estimation: reclassified command output as input tokens, tool args as output tokens
- Agent pane keyboard death from `extended-keys on`
- Copy-mode trap from `copy-selection` without `-no-clear`

## Uncommitted Changes (10 files)
- Unicode-safe rendering in agent_session_view, dialogs, text_utils
- Individual filter button hit zones for click accuracy
- Token input/output reclassification
- Arena compact metrics inline display
- tmux copy-selection-no-clear for drag highlight persistence
- Updated e2e test fixtures
