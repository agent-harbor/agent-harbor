### Overview

This document tracks the implementation of browser automation for GitHub Copilot's coding agent.

**Parent Document**: [Cloud-Automation.status.md](../Cloud-Automation.md)

**Current Status**: 🚧 Pending — Not yet started.

**Last Updated**: 2026-01-21

---

### Service Information

| Property       | Value                                                                        |
| -------------- | ---------------------------------------------------------------------------- |
| Provider       | GitHub (Microsoft)                                                           |
| Service Name   | GitHub Copilot Coding Agent                                                  |
| Domain         | `github.com`                                                                 |
| Agents Panel   | `github.com/copilot/agents`                                                  |
| Authentication | GitHub account                                                               |
| Subscription   | Individual ($10/mo), Business ($19/mo), Enterprise ($39/mo), Pro+ (enhanced) |

**Official Documentation:**

- [About Copilot Coding Agent](https://docs.github.com/en/copilot/concepts/agents/coding-agent/about-coding-agent)
- [Using Copilot Coding Agent](https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent)
- [Assigning Issues to Copilot](https://github.blog/ai-and-ml/github-copilot/assigning-and-completing-issues-with-coding-agent-in-github-copilot/)
- [Copilot Coding Agent 101](https://github.blog/ai-and-ml/github-copilot/github-copilot-coding-agent-101-getting-started-with-agentic-workflows-on-github/)

---

### Key Features

- **Issue-Based Workflow**: Assign GitHub issues to Copilot like a team member
- **Autonomous Execution**: Runs in GitHub Actions environment (cloud-based)
- **PR-Centric Output**: Creates and iterates on pull requests
- **Multi-Model Support**: Claude, Gemini, and OpenAI models available
- **Agent Skills**: Custom skills for specialized tasks (December 2025)
- **Emoji Feedback**: Copilot adds 👀 emoji when it starts working

**Note:** Copilot Workspace technical preview was sunset May 30, 2025. Focus is on the coding agent feature.

---

### UI Workflow

Based on [official documentation](https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent):

```
PREREQUISITES:
1. Copilot coding agent enabled for repository
2. Copilot Pro+, Business, or Enterprise subscription
3. Repository admin enables the feature

ASSIGNING AN ISSUE TO COPILOT:
Method 1: From GitHub Issue
1. Navigate to github.com/org/repo/issues/N
2. In right sidebar, click "Assignees"
3. Select "Copilot" from assignee list
4. Copilot adds 👀 emoji to acknowledge

Method 2: During Issue Creation
1. Create new issue at github.com/org/repo/issues/new
2. Fill in title and description
3. In assignee dropdown, select "Copilot"
4. Submit issue

Method 3: Natural Language
1. In issue comment, type "@copilot assign this to yourself"
2. Copilot self-assigns and starts work

Method 4: Agents Panel
1. Navigate to github.com/copilot/agents
2. Click "New task" or select repository
3. Describe task and assign

WHAT HAPPENS AFTER ASSIGNMENT:
1. Copilot adds 👀 emoji reaction
2. Kicks off GitHub Actions agent session
3. Creates branch and opens draft PR
4. Creates checklist of subtasks
5. Pushes commits as work progresses
6. Requests review when complete

MONITORING PROGRESS:
- Watch PR for updates
- View session logs
- Check timeline for "Copilot started work"
- Use agents panel at github.com/copilot/agents

PROVIDING FEEDBACK:
1. Leave PR review comments
2. @mention @copilot in comments
3. Copilot will revise based on feedback
4. Iterate until approved
```

---

### Milestones

#### CP.0 Enable Coding Agent (🚧 PENDING)

**Goal:** Detect if coding agent is enabled for the target repository.

**Deliverables:**

- [ ] Navigate to repository settings
- [ ] Check if Copilot coding agent is enabled
- [ ] Detect subscription level (affects availability)

**Note:** This may require admin access. If not enabled, automation should fail fast with clear error message.

---

#### CP.1 Issue Assignment (🚧 PENDING)

**Goal:** Assign a GitHub issue to Copilot.

**Deliverables:**

- [ ] Navigate to target issue URL
- [ ] Locate assignees section in sidebar
- [ ] Click to open assignee dropdown
- [ ] Select "Copilot" from list
- [ ] Verify 👀 emoji appears (acknowledgment)

**UI Elements:**

| Element           | Selector Pattern                                 | Notes          |
| ----------------- | ------------------------------------------------ | -------------- |
| Assignees section | `#assignees-section` or `.js-issue-sidebar-form` | Right sidebar  |
| Assignee dropdown | `details-menu[data-assignment-id]`               | Click to open  |
| Copilot option    | `[data-value="copilot"]` or text match           | Select Copilot |
| Emoji indicator   | `.js-reaction` with 👀                           | Confirmation   |

**Alternative Methods:**

- Comment with "@copilot assign this"
- Use agents panel at github.com/copilot/agents
- API: `POST /repos/{owner}/{repo}/issues/{issue_number}/assignees`

---

#### CP.2 PR Detection (🚧 PENDING)

**Goal:** Detect when Copilot creates a PR for the assigned issue.

**Deliverables:**

- [ ] Monitor issue for linked PR
- [ ] Detect PR creation event
- [ ] Extract PR URL
- [ ] Handle case where PR already exists

**Detection Methods:**

- Poll issue page for linked PRs
- Watch for timeline event "Copilot started work"
- Monitor notifications
- Use GitHub API for webhooks

---

#### CP.3 Progress Monitoring (🚧 PENDING)

**Goal:** Monitor Copilot's work on the PR.

**Deliverables:**

- [ ] Navigate to PR page
- [ ] Monitor commits being pushed
- [ ] Track checklist completion
- [ ] Detect session logs availability
- [ ] Handle task failure states

**PR Elements:**

| Element       | Description             | Notes                           |
| ------------- | ----------------------- | ------------------------------- |
| Commits list  | Shows iterative work    | Updates as Copilot works        |
| Checklist     | Task breakdown          | Shows completion status         |
| Session logs  | Detailed execution logs | May require expansion           |
| Status checks | CI/test results         | Copilot may iterate on failures |

---

#### CP.4 Feedback & Iteration (🚧 PENDING)

**Goal:** Provide feedback to Copilot via PR comments.

**Deliverables:**

- [ ] Submit PR review comment
- [ ] @mention @copilot in comment
- [ ] Wait for Copilot to respond
- [ ] Detect new commits from feedback

**Feedback Workflow:**

```
1. Review PR diff
2. Add comment with @copilot mention
3. Copilot processes feedback
4. New commits pushed
5. Repeat until satisfied
6. Approve and merge PR
```

---

#### CP.5 Result Extraction (🚧 PENDING)

**Goal:** Extract final results from completed PR.

**Deliverables:**

- [ ] Detect PR ready for review
- [ ] Extract PR URL
- [ ] Extract branch name
- [ ] List files changed
- [ ] Extract commit messages

---

#### CP.6 Authentication Handling (🚧 PENDING)

**Goal:** Handle GitHub authentication.

**Deliverables:**

- [ ] Detect logged-in state
- [ ] Detect login required
- [ ] Promote window for GitHub sign-in
- [ ] Handle 2FA/passkey challenges

---

### Login Verification (M0.V)

This section defines how to verify that the GitHub profile has a valid authenticated session for Copilot.

#### Verification Selectors

| Purpose                        | Selector                                             | Expected State |
| ------------------------------ | ---------------------------------------------------- | -------------- |
| GitHub avatar (logged in)      | `img.avatar, [data-testid="avatar"]`                 | Visible        |
| Sign in button (not logged in) | `a[href*="login"], button:has-text("Sign in")`       | Not visible    |
| Profile dropdown               | `.Header-link--profile, [aria-label="View profile"]` | Accessible     |
| Copilot agents panel           | `github.com/copilot/agents` accessible               | Page loads     |

#### Non-Destructive Verification Actions

**Primary Check:** Navigate to github.com and verify profile avatar is visible.

```typescript
// Verification for GitHub/Copilot login
const githubCheck: LoginCheck = {
  service: 'GitHub',
  profilePath: '~/.local/share/agent-browser-profiles/github-main/browsers/chromium',
  url: 'https://github.com',
  verifySteps: [
    { action: 'wait', selector: 'body', timeout: 5000 },
    { action: 'check', selector: 'img.avatar, [data-testid="avatar"]', expected: 'visible' },
    { action: 'check', selector: 'a[href*="/login"]', expected: 'not_visible' },
  ],
};
```

**Secondary Check:** Access profile settings.

1. Navigate to github.com
2. Click profile avatar
3. Click "Settings" in dropdown
4. Verify settings page loads

#### Copilot Agent Access Verification

Verify Copilot coding agent is accessible:

1. Navigate to github.com/copilot/agents
2. Check page loads (not 404 or redirect to login)
3. Verify agent tasks list or "New task" option visible
4. Confirm subscription status allows agent access

```typescript
// Extended verification for Copilot access
const copilotAgentsCheck: LoginCheck = {
  service: 'Copilot Agents',
  profilePath: '~/.local/share/agent-browser-profiles/github-main/browsers/chromium',
  url: 'https://github.com/copilot/agents',
  verifySteps: [
    { action: 'wait', selector: 'body', timeout: 5000 },
    {
      action: 'check',
      selector: '.copilot-agents-page, [data-testid="agents-list"]',
      expected: 'visible',
    },
    { action: 'check', selector: 'a[href*="/login"]', expected: 'not_visible' },
  ],
};
```

#### Profile & Settings Export

GitHub provides extensive data export:

1. Navigate to github.com/settings/admin
2. Look for "Export account data" option
3. This exports all account data including activity

**Note:** For verification purposes, simply checking profile access is sufficient:

- Navigate to github.com/settings/profile
- Verify profile page loads with user information
- Confirm can see bio, email, social links

---

### Agents Panel

Direct access at `github.com/copilot/agents`:

- View all active and completed tasks
- Start new tasks directly
- Monitor progress across repositories
- Access session logs

---

### Best Practices for Issues

From [GitHub documentation](https://docs.github.com/copilot/how-tos/agents/copilot-coding-agent/best-practices-for-using-copilot-to-work-on-tasks):

**Good Issue Characteristics:**

- Clear description of problem/work required
- Complete acceptance criteria
- Expected outcomes specified
- Relevant technical details
- Files that need changes (optional)

**Ideal Task Types:**

- Adding features
- Fixing bugs
- Extending tests
- Refactoring code
- Improving documentation

**Avoid:**

- Vague or open-ended tasks
- Tasks requiring external access
- Security-sensitive changes
- Large architectural rewrites

---

### Configuration

```toml
# ah.toml

[cloud_automation.copilot]
# Browser profile for GitHub automation
browser_profile = "github-work"

# Default repository (optional)
repository = "org/repo"

# Timeout for task completion (seconds)
timeout = 7200  # 2 hours

# Poll interval for monitoring (seconds)
poll_interval = 30
```

---

### CLI Commands

```bash
# Assign issue to Copilot
ah task --agent cloud-copilot \
  --workspace org/repo \
  --issue 123 \
  --browser-profile github-work

# Or create new issue and assign
ah task --agent cloud-copilot \
  --workspace org/repo \
  --browser-profile github-work \
  "Add rate limiting to API endpoints"

# Monitor Copilot task
ah agent follow-cloud-task <TASK_ID> \
  --browser-profile github-work
```

---

### Status Tracking

| Milestone | Status     | Description                   |
| --------- | ---------- | ----------------------------- |
| CP.0      | 🚧 Pending | Enable coding agent detection |
| CP.1      | 🚧 Pending | Issue assignment              |
| CP.2      | 🚧 Pending | PR detection                  |
| CP.3      | 🚧 Pending | Progress monitoring           |
| CP.4      | 🚧 Pending | Feedback & iteration          |
| CP.5      | 🚧 Pending | Result extraction             |
| CP.6      | 🚧 Pending | Authentication handling       |

---

### References

- [Cloud-Automation.status.md](../Cloud-Automation.md) — Parent status file
- [Copilot Coding Agent Docs](https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent) — Official docs
- [Assigning Issues Blog](https://github.blog/ai-and-ml/github-copilot/assigning-and-completing-issues-with-coding-agent-in-github-copilot/) — Detailed walkthrough
- [Best Practices](https://docs.github.com/copilot/how-tos/agents/copilot-coding-agent/best-practices-for-using-copilot-to-work-on-tasks) — Task guidelines


---

Archived milestone status record. See the [Org successor](../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) and the [migration inventory](../README.md).
