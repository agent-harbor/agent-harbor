### Overview

This document tracks the implementation of browser automation for Cursor's web-based coding agents.

**Parent Document**: [Cloud-Automation.status.md](../Cloud-Automation.md)

**Current Status**: 🚧 Pending — Not yet started.

**Last Updated**: 2026-01-21

---

### Service Information

| Property       | Value                              |
| -------------- | ---------------------------------- |
| Provider       | Anysphere                          |
| Service Name   | Cursor Agents (Web)                |
| Domain         | `cursor.com/agents`                |
| Authentication | Cursor account                     |
| Subscription   | Pro ($20/mo), Business, Enterprise |

**Official Documentation:**

- [Cursor Agents](https://cursor.com/agents)
- [Cursor on Web and Mobile](https://cursor.com/blog/agent-web)
- [Cursor Learn - Agents](https://cursor.com/learn/agents)
- [Cursor Features](https://cursor.com/features)

---

### Key Features

- **Web & Mobile Access**: PWA installable on iOS/Android
- **Background Tasks**: Agents run while you're away
- **Parallel Agents**: Run up to 8 agents simultaneously
- **Rich Context**: Images, follow-up instructions supported
- **Slack Integration**: Start tasks via "@Cursor" mentions
- **Team Collaboration**: Review diffs, create PRs from web
- **IDE Handoff**: Seamlessly transition to desktop Cursor
- **Kanban View**: Visual task management

---

### UI Workflow

Based on [official documentation](https://cursor.com/blog/agent-web):

```
ACCESSING CURSOR AGENTS:
1. Navigate to cursor.com/agents
2. Sign in with Cursor account
3. Agents dashboard loads
4. Optional: Install as PWA for native experience

CONNECTING REPOSITORY:
1. Link GitHub/GitLab repository
2. Grant necessary permissions
3. Repository appears in workspace list

STARTING A TASK:
1. Click "New Agent" or select repository
2. Enter task description
3. Add rich context (images, files) if needed
4. Submit task
5. Agent works in background

MONITORING:
- Kanban view shows all agents
- Real-time status updates
- Slack notifications on completion
- View progress from any device

PARALLEL AGENTS:
- Run multiple agents on same task
- Compare results side by side
- Merge best outcomes
- Up to 8 agents in parallel

COMPLETING WORK:
- Review agent diffs
- Create PR directly from web
- Or hand off to Cursor IDE
- Share agent URLs with team
```

---

### Milestones

#### CU.0 Account & Repository Setup (🚧 PENDING)

**Goal:** Handle initial setup and repository connection.

**Deliverables:**

- [ ] Navigate to cursor.com/agents
- [ ] Detect login state
- [ ] Connect repository (if not already)
- [ ] Handle OAuth for GitHub/GitLab

---

#### CU.1 Task Submission (🚧 PENDING)

**Goal:** Submit coding task via web interface.

**Deliverables:**

- [ ] Locate "New Agent" or task creation
- [ ] Select target repository
- [ ] Enter task description
- [ ] Add rich context (optional)
- [ ] Submit and detect task started

**UI Elements:**

| Element        | Selector Pattern     | Notes                |
| -------------- | -------------------- | -------------------- |
| New Agent      | Button to start task | Primary CTA          |
| Task input     | Text area or prompt  | Task description     |
| Context upload | File/image input     | Optional attachments |
| Submit         | Start agent button   | Initiates task       |

---

#### CU.2 Progress Monitoring (🚧 PENDING)

**Goal:** Monitor background agent execution.

**Deliverables:**

- [ ] Locate agent in Kanban view
- [ ] Track status (queued/running/complete)
- [ ] Detect Slack notification (if configured)
- [ ] Handle failure states

**Agent States:**

- Queued
- Running
- Needs Review
- Completed
- Failed

---

#### CU.3 Result Extraction (🚧 PENDING)

**Goal:** Extract results and create PRs.

**Deliverables:**

- [ ] Detect agent completion
- [ ] View agent diff
- [ ] Click "Create PR" button
- [ ] Extract PR URL
- [ ] Handle IDE handoff (optional)

**Output Options:**

- Create GitHub PR directly
- Hand off to Cursor IDE
- Share agent URL with team

---

#### CU.4 Authentication Handling (🚧 PENDING)

**Goal:** Handle Cursor account authentication.

**Deliverables:**

- [ ] Detect logged-in state
- [ ] Detect login required
- [ ] Promote window for sign-in
- [ ] Handle session expiration

---

### Slack Integration

Cursor Agents support Slack integration:

1. Configure Slack in Cursor settings
2. Receive notifications when tasks complete
3. Start tasks with "@Cursor" mention in Slack
4. Link Slack workspace to Cursor account

---

### Login Verification (M0.V)

This section defines how to verify that the Cursor profile has a valid authenticated session.

#### Verification Selectors

| Purpose                        | Selector                                       | Expected State                |
| ------------------------------ | ---------------------------------------------- | ----------------------------- |
| User account menu (logged in)  | `.user-menu, [data-testid="account-menu"]`     | Visible                       |
| Sign in button (not logged in) | `button:has-text("Sign in"), a[href*="login"]` | Not visible                   |
| Agents dashboard               | `.agents-dashboard, .kanban-view`              | Accessible                    |
| Repository list                | `.workspace-list, .repo-selector`              | Contains items (if connected) |

#### Non-Destructive Verification Actions

**Primary Check:** Navigate to cursor.com/agents and verify account menu is visible.

```typescript
// Verification for Cursor login
const cursorCheck: LoginCheck = {
  service: 'Cursor',
  profilePath: '~/.local/share/agent-browser-profiles/cursor-main/browsers/chromium',
  url: 'https://cursor.com/agents',
  verifySteps: [
    { action: 'wait', selector: 'body', timeout: 5000 },
    { action: 'check', selector: '.user-menu, [data-testid="account-menu"]', expected: 'visible' },
    { action: 'check', selector: 'button:has-text("Sign in")', expected: 'not_visible' },
  ],
};
```

**Secondary Check:** Access agents list to verify workspace connection.

1. Navigate to cursor.com/agents
2. Verify Kanban/agents view loads
3. Check for connected repository list
4. Confirm user can see agent history

#### Agent History Verification

Cursor agents page shows task history:

1. Navigate to cursor.com/agents
2. Verify Kanban board loads
3. Check for previous agent tasks (if any)
4. Verify "New Agent" button is accessible

**Note:** Unlike ChatGPT/Claude, Cursor doesn't have a universal chat history export. Verification relies on UI element visibility.

---

### Configuration

```toml
# ah.toml

[cloud_automation.cursor]
# Browser profile for Cursor automation
browser_profile = "cursor-work"

# Default repository (optional)
repository = "org/repo"

# Task timeout (seconds)
timeout = 3600  # 1 hour

# Number of parallel agents (if supported)
parallel_agents = 1
```

---

### CLI Commands

```bash
# Submit coding task to Cursor Agents
ah task --agent cloud-cursor \
  --workspace org/repo \
  --browser-profile cursor-work \
  "Refactor the authentication module to use JWT tokens"

# Monitor task
ah agent follow-cloud-task <TASK_ID> \
  --browser-profile cursor-work
```

---

### Status Tracking

| Milestone | Status     | Description                |
| --------- | ---------- | -------------------------- |
| CU.0      | 🚧 Pending | Account & repository setup |
| CU.1      | 🚧 Pending | Task submission            |
| CU.2      | 🚧 Pending | Progress monitoring        |
| CU.3      | 🚧 Pending | Result extraction          |
| CU.4      | 🚧 Pending | Authentication handling    |

---

### References

- [Cloud-Automation.status.md](../Cloud-Automation.md) — Parent status file
- [Cursor Agents](https://cursor.com/agents) — Web app
- [Agent Web Blog](https://cursor.com/blog/agent-web) — Launch announcement
- [Cursor Learn](https://cursor.com/learn/agents) — Agent documentation


---

Archived milestone status record. See the [Org successor](../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) and the [migration inventory](../README.md).
