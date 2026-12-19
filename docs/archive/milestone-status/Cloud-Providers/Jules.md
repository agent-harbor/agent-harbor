### Overview

This document tracks the implementation of browser automation for Google's Jules AI coding agent.

**Parent Document**: [Cloud-Automation.status.md](../Cloud-Automation.md)

**Current Status**: 🚧 Pending — Not yet started.

**Last Updated**: 2026-01-21

---

### Service Information

| Property       | Value                                                                     |
| -------------- | ------------------------------------------------------------------------- |
| Provider       | Google                                                                    |
| Service Name   | Jules                                                                     |
| Domain         | `jules.google`                                                            |
| Docs           | `jules.google/docs/`                                                      |
| Authentication | Google account                                                            |
| Subscription   | Free (15 tasks/day, 3 concurrent), AI Pro ($19.99/mo), Ultra ($124.99/mo) |

**Official Documentation:**

- [Jules Getting Started](https://jules.google/docs/)
- [Jules Homepage](https://jules.google/)
- [Jules Tools CLI](https://developers.googleblog.com/en/meet-jules-tools-a-command-line-companion-for-googles-async-coding-agent/)
- [Jules GA Announcement](https://blog.google/technology/google-labs/jules-now-available/)

---

### Key Features

- **Async Execution**: Tasks run in secure VMs in the background (not synchronous)
- **Powered by Gemini 2.5 Pro**: Google's latest model for code understanding
- **GitHub Integration**: Direct workflow integration, creates standard PRs
- **Plan-First Approach**: Jules proposes a plan before making any code changes
- **Audio Changelogs**: Generates audio summaries of changes
- **AGENTS.md Support**: Repository config file for better context

---

### UI Workflow

Based on [official documentation](https://jules.google/docs/):

```
INITIAL SETUP (one-time):
1. Navigate to jules.google
2. Click "Try Jules"
3. Sign in with Google account
4. Accept privacy notice
5. Click "Connect to GitHub account"
   - Complete GitHub OAuth
   - Select repositories (all or specific)
6. Redirected back to Jules (refresh if needed)
7. Repo selector and prompt input appear

TASK SUBMISSION:
1. Navigate to jules.google
2. Select repository from dropdown
3. Select branch (default branch pre-selected)
4. Write task description in prompt input
5. (Optional) Add environment setup scripts
6. Click "Give me a plan" button
7. Review proposed plan
8. Approve plan to start execution
9. Enable browser notifications when prompted

MONITORING:
- Jules works asynchronously in background
- Check Settings → Notifications for alerts
- Receive notification when task completes
- Review PR on GitHub when ready
```

---

### Milestones

#### J.0 Initial Setup & GitHub Connection (🚧 PENDING)

**Goal:** Handle first-time setup and GitHub OAuth flow.

**Deliverables:**

- [ ] Navigate to jules.google
- [ ] Detect if already connected to GitHub
- [ ] If not connected: click "Connect to GitHub account"
- [ ] Handle GitHub OAuth authorization
- [ ] Wait for redirect back to Jules

**UI Elements:**

| Element             | Description      | Notes               |
| ------------------- | ---------------- | ------------------- |
| Try Jules button    | Initial CTA      | First-time visitors |
| Connect to GitHub   | OAuth initiation | One-time setup      |
| Privacy notice      | Accept dialog    | First-time only     |
| Sign in with Google | Auth button      | If not logged in    |

---

#### J.1 Repository & Branch Selection (🚧 PENDING)

**Goal:** Select target repository and branch.

**Deliverables:**

- [ ] Locate repository selector dropdown
- [ ] Select target repository
- [ ] Locate branch selector (if visible)
- [ ] Select target branch (or accept default)
- [ ] Verify selection is reflected in UI

**UI Elements:**

| Element         | Description                   | Notes                       |
| --------------- | ----------------------------- | --------------------------- |
| Repo selector   | Dropdown with connected repos | Shows after GitHub connect  |
| Branch selector | Dropdown with branches        | Default branch pre-selected |
| Prompt input    | Task description textarea     | Appears after repo selected |

---

#### J.2 Task Submission (🚧 PENDING)

**Goal:** Submit coding task and request a plan.

**Deliverables:**

- [ ] Locate prompt input textarea
- [ ] Enter task description
- [ ] (Optional) Add environment setup scripts
- [ ] Click "Give me a plan" button
- [ ] Wait for plan generation

**UI Elements:**

| Element           | Selector Pattern                    | Notes                  |
| ----------------- | ----------------------------------- | ---------------------- |
| Prompt input      | `textarea` or `[role="textbox"]`    | Task description       |
| Give me a plan    | `button:has-text("Give me a plan")` | Submits task           |
| Environment setup | Expandable section                  | Optional configuration |

**Task Characteristics:**

- Plans generated before code changes
- User must approve plan before execution
- Tasks run asynchronously in Google Cloud VMs

---

#### J.3 Plan Review & Approval (🚧 PENDING)

**Goal:** Review proposed plan and approve execution.

**Deliverables:**

- [ ] Detect plan generated state
- [ ] Extract plan summary
- [ ] Locate approve/reject buttons
- [ ] Click approve to start execution
- [ ] Handle plan rejection flow

**UI Elements:**

| Element        | Description            | Notes              |
| -------------- | ---------------------- | ------------------ |
| Plan display   | Shows proposed changes | Before approval    |
| Approve button | Starts execution       | Commits to changes |
| Reject/Edit    | Modify plan            | Request changes    |

**Plan-First Philosophy:**

- No code changes until plan approved
- User reviews approach before work begins
- Can reject and request different approach

---

#### J.4 Progress Monitoring (🚧 PENDING)

**Goal:** Monitor async task execution.

**Deliverables:**

- [ ] Enable browser notifications
- [ ] Detect task started state
- [ ] Monitor task progress (if visible)
- [ ] Detect task completion notification
- [ ] Handle task failure notifications

**Monitoring Options:**

- Browser notifications (recommended)
- Periodic page refresh
- Jules Tools CLI (`jules status`)

---

#### J.5 Result Extraction (🚧 PENDING)

**Goal:** Extract task results and PR information.

**Deliverables:**

- [ ] Detect task completion
- [ ] Extract PR URL from results
- [ ] Extract summary of changes
- [ ] Handle failed task results

**Output:**

- GitHub PR link
- Summary of changes made
- Audio changelog (optional)

---

#### J.6 Authentication Handling (🚧 PENDING)

**Goal:** Handle Google account authentication.

**Deliverables:**

- [ ] Detect logged-in state (Google avatar visible)
- [ ] Detect login required state
- [ ] Promote window for Google sign-in
- [ ] Handle session expiration

**Login Detection:**

| State                | Indicator                   | Action         |
| -------------------- | --------------------------- | -------------- |
| Logged in            | Google avatar visible       | Proceed        |
| Login required       | Sign-in button visible      | Promote window |
| GitHub not connected | "Connect to GitHub" visible | Initiate OAuth |

---

### Login Verification (M0.V)

This section defines how to verify that the Jules profile has a valid authenticated session.

#### Verification Selectors

| Purpose                         | Selector                                                             | Expected State        |
| ------------------------------- | -------------------------------------------------------------------- | --------------------- |
| Google avatar (logged in)       | `img[src*="googleusercontent"], [aria-label*="Google Account"]`      | Visible               |
| Sign in button (not logged in)  | `button:has-text("Sign in with Google"), a[href*="accounts.google"]` | Not visible           |
| Repository selector (connected) | `.repo-selector, [data-testid="repo-dropdown"]`                      | Populated with repos  |
| GitHub connected                | No "Connect to GitHub" button visible                                | GitHub OAuth complete |

#### Non-Destructive Verification Actions

**Primary Check:** Navigate to jules.google and verify Google avatar is visible.

```typescript
// Verification for Jules login
const julesCheck: LoginCheck = {
  service: 'Jules',
  profilePath: '~/.local/share/agent-browser-profiles/jules-main/browsers/chromium',
  url: 'https://jules.google',
  verifySteps: [
    { action: 'wait', selector: 'body', timeout: 5000 },
    {
      action: 'check',
      selector: 'img[src*="googleusercontent"], [aria-label*="Google Account"]',
      expected: 'visible',
    },
    { action: 'check', selector: 'button:has-text("Sign in")', expected: 'not_visible' },
    { action: 'check', selector: 'button:has-text("Connect to GitHub")', expected: 'not_visible' },
  ],
};
```

**Secondary Check:** Verify GitHub connection.

1. Navigate to jules.google
2. Check for repository dropdown/selector
3. Verify repositories are listed (GitHub connected)
4. Confirm task input is accessible

#### Dual Authentication Verification

Jules requires both Google AND GitHub auth:

**Google Account:**

- Avatar visible in top-right
- No sign-in prompts
- Can access settings

**GitHub Connection:**

- Repository selector shows repos
- No "Connect to GitHub" button
- Branch selector functional

**Note:** Jules shows task history in the dashboard:

1. Navigate to jules.google
2. Check for previous tasks (if any)
3. Verify can access task details
4. Confirm "New task" flow available

---

### AGENTS.md Support

Jules looks for `AGENTS.md` in repository root for better context:

```markdown
# Project Overview

This is a TypeScript web application using React and Vite.

# Build Instructions

npm install
npm run build

# Testing

npm test

# Code Style

- Use TypeScript strict mode
- Prefer functional components
- Use Tailwind CSS for styling
```

---

### Configuration

```toml
# ah.toml

[cloud_automation.jules]
# Browser profile for Jules automation
browser_profile = "google-work"

# Default repository (optional)
repository = "org/repo"

# Default branch (optional)
branch = "main"

# Task timeout (seconds)
timeout = 3600  # 1 hour (async tasks can be long)
```

---

### CLI Commands

```bash
# Submit coding task to Jules
ah task --agent cloud-jules \
  --workspace org/repo \
  --branch main \
  --browser-profile google-work \
  "Add unit tests for the auth module"

# Monitor Jules task
ah agent follow-cloud-task <TASK_ID> \
  --browser-profile google-work
```

---

### Status Tracking

| Milestone | Status     | Description                       |
| --------- | ---------- | --------------------------------- |
| J.0       | 🚧 Pending | Initial setup & GitHub connection |
| J.1       | 🚧 Pending | Repository & branch selection     |
| J.2       | 🚧 Pending | Task submission                   |
| J.3       | 🚧 Pending | Plan review & approval            |
| J.4       | 🚧 Pending | Progress monitoring               |
| J.5       | 🚧 Pending | Result extraction                 |
| J.6       | 🚧 Pending | Authentication handling           |

---

### References

- [Cloud-Automation.status.md](../Cloud-Automation.md) — Parent status file
- [Jules Documentation](https://jules.google/docs/) — Official getting started guide
- [Jules Blog](https://blog.google/technology/google-labs/jules/) — Launch announcement
- [DataCamp Jules Tutorial](https://www.datacamp.com/tutorial/google-jules) — Step-by-step guide


---

Archived milestone status record. See the [Org successor](../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) and the [migration inventory](../README.md).
