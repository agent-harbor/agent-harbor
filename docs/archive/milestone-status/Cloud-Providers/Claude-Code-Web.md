### Overview

This document tracks the implementation of browser automation for Anthropic's Claude Code on the Web.

**Parent Document**: [Cloud-Automation.status.md](../Cloud-Automation.md)

**Current Status**: 🚧 Pending — Not yet started.

**Last Updated**: 2026-01-21

---

### Service Information

| Property       | Value                                            |
| -------------- | ------------------------------------------------ |
| Provider       | Anthropic                                        |
| Service Name   | Claude Code on the Web                           |
| Domain         | `claude.ai/code`                                 |
| Authentication | Anthropic account                                |
| Subscription   | Pro ($20/mo), Max ($100-200/mo with usage-based) |

**Official Documentation:**

- [Claude Code on the Web](https://code.claude.com/docs/en/claude-code-on-the-web)
- [Claude Code Announcement](https://claude.com/blog/claude-code-on-the-web)
- [Claude Code Complete Guide](https://www.cursor-ide.com/blog/claude-code-on-the-web)

---

### Key Features

- **Browser-Based**: No local installation required
- **GitHub Integration**: Connect repositories via OAuth
- **Isolated Sandbox**: Secure execution with network/filesystem restrictions
- **Parallel Tasks**: Multiple tasks simultaneously (3 on Pro, 10+ on Max)
- **Teleport**: Transfer web session to terminal with `/teleport` or `--teleport`
- **CLAUDE.md Support**: Repository config for context
- **200K Context**: Handles repositories up to ~50,000 lines

---

### UI Workflow

Based on [official documentation](https://code.claude.com/docs/en/claude-code-on-the-web):

```
INITIAL SETUP (one-time):
1. Navigate to claude.ai/code
2. Sign in with Anthropic account
3. Click "Connect to GitHub"
   - Complete GitHub OAuth
   - Select repositories (all or specific)
4. Ensure CLAUDE.md file exists in repos for context

TASK SUBMISSION:
1. Navigate to claude.ai/code
2. Select repository from connected list
3. Describe coding task in prompt input
4. Click submit to start task
5. Task runs in isolated sandbox

MONITORING:
- Real-time progress display
- View current file being edited
- See execution logs
- Multiple concurrent tasks possible (plan tier dependent)

TELEPORT TO TERMINAL:
Option 1: From web interface, run /teleport command
Option 2: In terminal, run `claude --teleport <session-id>`
Option 3: From /tasks menu, press 't' to teleport

COMPLETION:
- Task creates GitHub PR
- View diff before merge
- Download changes locally if preferred
```

---

### Milestones

#### CC.0 Initial Setup & GitHub Connection (🚧 PENDING)

**Goal:** Handle GitHub OAuth connection flow.

**Deliverables:**

- [ ] Navigate to claude.ai/code
- [ ] Detect if GitHub already connected
- [ ] If not connected: initiate OAuth flow
- [ ] Handle GitHub authorization
- [ ] Wait for redirect back to Claude Code

**UI Elements:**

| Element           | Description     | Notes            |
| ----------------- | --------------- | ---------------- |
| Connect to GitHub | OAuth button    | One-time setup   |
| Repository list   | Connected repos | After OAuth      |
| Sign in           | Anthropic auth  | If not logged in |

---

#### CC.1 Repository Selection (🚧 PENDING)

**Goal:** Select target repository for task.

**Deliverables:**

- [ ] Display connected repositories
- [ ] Select target repository
- [ ] Handle case where repo not connected
- [ ] Verify CLAUDE.md exists (optional warning)

---

#### CC.2 Task Submission (🚧 PENDING)

**Goal:** Submit coding task.

**Deliverables:**

- [ ] Locate task input/prompt field
- [ ] Enter task description
- [ ] Submit task
- [ ] Detect task started in sandbox

**UI Elements:**

| Element             | Selector Pattern          | Notes            |
| ------------------- | ------------------------- | ---------------- |
| Task input          | `textarea` or prompt area | Task description |
| Submit button       | Primary action button     | Starts task      |
| Repository selector | Dropdown or list          | Target repo      |

---

#### CC.3 Progress Monitoring (🚧 PENDING)

**Goal:** Monitor task execution.

**Deliverables:**

- [ ] Detect task running state
- [ ] Stream progress updates
- [ ] Show current file being edited
- [ ] Capture execution logs
- [ ] Detect completion

**Task States:**

- Starting
- Running (file operations visible)
- Completed
- Failed

---

#### CC.4 Result Extraction (🚧 PENDING)

**Goal:** Extract results and PR information.

**Deliverables:**

- [ ] Detect task completion
- [ ] Extract PR URL
- [ ] Extract changed files list
- [ ] Handle teleport option

---

#### CC.5 Authentication Handling (🚧 PENDING)

**Goal:** Handle Anthropic account authentication.

**Deliverables:**

- [ ] Detect logged-in state
- [ ] Detect login required
- [ ] Promote window for sign-in
- [ ] Handle session expiration

---

### Login Verification (M0.V)

This section defines how to verify that the Claude profile has a valid authenticated session.

#### Verification Selectors

| Purpose                        | Selector                                    | Expected State                |
| ------------------------------ | ------------------------------------------- | ----------------------------- |
| User menu (logged in)          | `[data-testid="user-menu"], .user-avatar`   | Visible                       |
| Sign in button (not logged in) | `a[href*="login"], button:has-text("Sign")` | Not visible                   |
| Settings access                | User menu → Settings                        | Accessible                    |
| Conversation list              | `.conversation-list`                        | Contains items (if any exist) |

#### Non-Destructive Verification Actions

**Primary Check:** Navigate to claude.ai and verify user menu is accessible.

```typescript
// Verification for Claude login
const claudeCheck: LoginCheck = {
  service: 'Claude',
  profilePath: '~/.local/share/agent-browser-profiles/claude-main/browsers/chromium',
  url: 'https://claude.ai',
  verifySteps: [
    { action: 'wait', selector: 'body', timeout: 5000 },
    { action: 'check', selector: '[data-testid="user-menu"], .user-avatar', expected: 'visible' },
    { action: 'check', selector: 'a[href*="login"]', expected: 'not_visible' },
  ],
};
```

**Secondary Check:** Access settings to verify full account access.

1. Click user menu (avatar in top-right or sidebar)
2. Click "Settings" in dropdown
3. Verify settings panel loads
4. Navigate to "Privacy" section to confirm export option visible

#### Conversation Export (Verification Method)

Claude offers conversation export through Settings → Privacy:

1. Navigate to claude.ai
2. Click user menu (avatar)
3. Select "Settings"
4. Click "Privacy" tab
5. Look for "Request conversation export" or "Export data" (don't click)

**Export verification selector:**

```
[data-testid="settings-privacy"] button:has-text("Export")
```

**Note:** Export sends data to user's email. For verification, confirm the button is accessible.

---

### CLAUDE.md Support

Claude Code looks for `CLAUDE.md` in repository root:

```markdown
# Project Context

This is a Rust web service using Axum.

# Build Commands

cargo build
cargo test

# Code Style

- Use Rust 2021 edition
- Prefer async/await over threads
- Use thiserror for error handling

# Testing

Run `cargo test` before committing.
```

---

### Configuration

```toml
# ah.toml

[cloud_automation.claude_code]
# Browser profile for Claude Code automation
browser_profile = "anthropic-work"

# Default repository (optional)
repository = "org/repo"

# Task timeout (seconds)
timeout = 3600  # 1 hour

# Auto-teleport to terminal on completion
auto_teleport = false
```

---

### CLI Commands

```bash
# Submit coding task to Claude Code Web
ah task --agent cloud-claude-code \
  --workspace org/repo \
  --browser-profile anthropic-work \
  "Add input validation to the user registration endpoint"

# Monitor task
ah agent follow-cloud-task <TASK_ID> \
  --browser-profile anthropic-work
```

---

### Status Tracking

| Milestone | Status     | Description                       |
| --------- | ---------- | --------------------------------- |
| CC.0      | 🚧 Pending | Initial setup & GitHub connection |
| CC.1      | 🚧 Pending | Repository selection              |
| CC.2      | 🚧 Pending | Task submission                   |
| CC.3      | 🚧 Pending | Progress monitoring               |
| CC.4      | 🚧 Pending | Result extraction                 |
| CC.5      | 🚧 Pending | Authentication handling           |

---

### References

- [Cloud-Automation.status.md](../Cloud-Automation.md) — Parent status file
- [Claude Code on Web Docs](https://code.claude.com/docs/en/claude-code-on-the-web) — Official documentation
- [Claude Code Blog](https://claude.com/blog/claude-code-on-the-web) — Launch announcement
- [Complete Guide](https://www.cursor-ide.com/blog/claude-code-on-the-web) — Detailed walkthrough


---

Archived milestone status record. See the [Org successor](../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) and the [migration inventory](../README.md).
