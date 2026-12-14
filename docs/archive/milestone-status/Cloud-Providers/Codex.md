### Overview

This document tracks the implementation of browser automation for **OpenAI Codex**, a cloud coding agent accessible at chatgpt.com/codex.

**Note:** For ChatGPT's regular chat interface automation (used for research queries), see [ChatGPT.status.md](../../../../electron-app/src/main/browser-automation/adapters/docs/ChatGPT.status.md).

**Parent Document**: [Cloud-Automation.status.md](../Cloud-Automation.md)

**Current Status**: 🚧 Pending — Not yet started.

**Last Updated**: 2026-01-22

---

### Service Information

| Property       | Value                                                         |
| -------------- | ------------------------------------------------------------- |
| Provider       | OpenAI                                                        |
| Service Name   | Codex                                                         |
| Domain         | `chatgpt.com/codex`                                           |
| Settings       | `chatgpt.com/codex/settings/environments`                     |
| Authentication | OpenAI account (email/password, Google, Microsoft, Apple SSO) |
| Subscription   | Plus ($20/mo), Pro ($200/mo), Team, Enterprise                |

**Official Documentation:**

- [Codex Quickstart](https://developers.openai.com/codex/quickstart/)
- [Codex Web](https://developers.openai.com/codex/cloud/)
- [Codex CLI](https://developers.openai.com/codex/cli/)
- [Using Codex with ChatGPT Plan](https://help.openai.com/en/articles/11369540-using-codex-with-your-chatgpt-plan)

---

### UI Workflow

Based on [official documentation](https://developers.openai.com/codex/quickstart/):

```
INITIAL SETUP (one-time):
1. Navigate to chatgpt.com/codex
2. Click "Get Started"
3. Click "Connect to GitHub"
   - Redirects to GitHub OAuth
   - Authorize OpenAI
   - Select repositories (all or specific)
4. Complete MFA setup if prompted
   - Scan QR code with authenticator app
5. Click "Install and Authorize"
6. Create environment:
   - Select GitHub organization
   - Select repository
   - Click "Create environment"
7. Configure environment (optional):
   - Toggle "Agent internet access" if needed
   - Review data controls

TASK SUBMISSION:
1. Navigate to chatgpt.com/codex
2. Select environment/workspace from dropdown
3. Type task description in input
4. Click "Code" button (or "Ask" for questions)
5. Monitor progress:
   - View logs in real-time
   - Or let task run in background
6. Review results:
   - View proposed changes in diff view
   - Task typically takes 1-30 minutes
7. Accept changes:
   - Click "Create Pull Request"
   - Or apply changes locally
```

---

### Milestones

#### C.0 GitHub Connection Setup (🚧 PENDING)

**Goal:** Automate the initial GitHub connection flow.

**Note:** This is typically a one-time setup. Browser automation may need to handle this if the profile doesn't have an existing connection.

**Deliverables:**

- [ ] Detect if GitHub is already connected
- [ ] If not connected: initiate OAuth flow
- [ ] Handle GitHub authorization page
- [ ] Repository selection (all vs. specific)
- [ ] Return to Codex after authorization

**Flow Detection:**

| State             | Indicator                          | Action                 |
| ----------------- | ---------------------------------- | ---------------------- |
| Not connected     | "Connect to GitHub" button visible | Initiate OAuth         |
| Connected         | Environment selector visible       | Proceed to task        |
| OAuth in progress | GitHub.com URL                     | Wait for redirect back |

---

#### C.1 Environment/Workspace Selection (🚧 PENDING)

**Goal:** Automate workspace and environment selection.

**Deliverables:**

- [ ] Detect available environments
- [ ] Select target environment from dropdown
- [ ] Handle environment creation if needed
- [ ] Verify environment is ready for tasks

**UI Elements:**

| Element              | Description                 | Notes                         |
| -------------------- | --------------------------- | ----------------------------- |
| Environment dropdown | Select workspace/repo       | May show org > repo hierarchy |
| Create environment   | Add new environment         | Opens configuration modal     |
| Environment status   | Ready/configuring indicator | Wait for "ready" state        |

**Configuration Options:**

- Repository selection
- Branch selection (optional)
- Internet access toggle
- Setup scripts (optional)

---

#### C.2 Task Submission (🚧 PENDING)

**Goal:** Automate coding task submission.

**Deliverables:**

- [ ] Locate task input field
- [ ] Enter task description
- [ ] Click "Code" button to start task
- [ ] Capture task ID for monitoring
- [ ] Handle submission errors

**UI Elements:**

| Element     | Selector Pattern                         | Notes                       |
| ----------- | ---------------------------------------- | --------------------------- |
| Task input  | `[data-testid="task-input"]` or textarea | Main task description field |
| Code button | `button:has-text("Code")`                | Starts coding task          |
| Ask button  | `button:has-text("Ask")`                 | For questions (not tasks)   |

**Task Types:**

- **Code**: Autonomous coding task (creates changes)
- **Ask**: Question about codebase (no changes)

---

#### C.3 Progress Monitoring (🚧 PENDING)

**Goal:** Monitor task execution and capture progress.

**Deliverables:**

- [ ] Detect task started state
- [ ] Stream log output in real-time
- [ ] Detect task completion
- [ ] Capture completion status (success/failure)
- [ ] Extract any error messages

**Task States:**

| State     | Indicator                | Notes                            |
| --------- | ------------------------ | -------------------------------- |
| Queued    | "Starting..." or spinner | Task accepted, pending execution |
| Running   | Log output streaming     | Task actively executing          |
| Completed | Diff view shown          | Task finished successfully       |
| Failed    | Error message displayed  | Task encountered error           |

**Monitoring Options:**

- Real-time log viewing
- Background execution (check later)
- Task duration: typically 1-30 minutes

---

#### C.4 Result Review and PR Creation (🚧 PENDING)

**Goal:** Extract results and create pull requests.

**Deliverables:**

- [ ] Detect task completion
- [ ] Extract diff summary
- [ ] List files changed
- [ ] Click "Create Pull Request" button
- [ ] Capture PR URL
- [ ] Handle PR creation errors

**UI Elements:**

| Element          | Description            | Notes                      |
| ---------------- | ---------------------- | -------------------------- |
| Diff view        | Shows proposed changes | File-by-file diff          |
| Create PR button | Creates GitHub PR      | May include PR description |
| Apply locally    | Alternative to PR      | Downloads changes          |
| Discard          | Reject changes         | Clears task results        |

**PR Output:**

- PR URL (e.g., `github.com/org/repo/pull/123`)
- Branch name (auto-generated)
- Commit message (from task description)

---

#### C.5 Authentication Handling (🚧 PENDING)

**Goal:** Handle login state and authentication flows.

**Deliverables:**

- [ ] Detect logged-in state
- [ ] Detect login required state
- [ ] Raise a login request and park the automation; resume after the verified carry ([Interactive-Login-Requests.md](../../../../specs/Interactive-Login-Requests.md))
- [ ] Detect session expiration
- [ ] Handle MFA challenges

**Login Detection:**

| State           | Indicator                | Action                  |
| --------------- | ------------------------ | ----------------------- |
| Logged in       | User avatar/menu visible | Proceed with automation |
| Login required  | Login form visible       | Raise a login request   |
| Session expired | Redirect to login        | Raise a login request   |
| MFA required    | MFA input visible        | Raise a login request   |

---

### Mock Test Implementation

#### Mock Codex Page (`/codex`)

Existing mock at `tests/tools/mock-cloud-agent-service/` should be extended with:

- Environment selector
- Task input and "Code" button
- Log streaming simulation
- Diff view with "Create PR" button

---

### Configuration

```toml
# ah.toml

[cloud_automation.codex]
# Browser profile for Codex automation
browser_profile = "chatgpt-work"

# ChatGPT account username for profile discovery
username = "user@example.com"

# Timeout for Codex tasks (seconds)
task_timeout = 1800  # 30 minutes

# Default workspace/environment
workspace = "my-repo"

# Default branch (optional)
branch = "main"

# Auto-create PR on task completion
auto_create_pr = true
```

---

### CLI Commands

```bash
# Submit coding task to Codex
ah task --agent cloud-codex \
  --workspace my-repo \
  --branch feature/auth \
  --browser-profile chatgpt-work \
  "Implement JWT authentication middleware"

# Monitor Codex task
ah agent follow-cloud-task <TASK_ID> \
  --browser-profile chatgpt-work \
  --output-format json
```

---

### Profile Setup

Users need to create a browser profile with ChatGPT login expectations:

```json
{
  "schemaVersion": 1,
  "profileName": "chatgpt-work",
  "description": "Work ChatGPT account for Codex automation",
  "createdAt": "2026-01-22T12:00:00Z",
  "updatedAt": "2026-01-22T12:00:00Z",
  "createdBy": ["ah", "v0.1.0"],
  "loginExpectations": [
    {
      "origins": ["https://chatgpt.com"],
      "username": "user@example.com"
    }
  ]
}
```

**First-time setup:**

1. Create profile directory manually or via `ah profile create chatgpt-work`
2. Run automation; the missing login raises a login request
3. Complete OAuth/MFA on the request's system-Chromium surface (`ah desktop login-session`)
4. The session is carried into the profile and verified there

---

### Risks & Mitigations

| Risk                       | Likelihood | Impact | Mitigation                                       |
| -------------------------- | ---------- | ------ | ------------------------------------------------ |
| UI changes break selectors | High       | Medium | Mock tests catch drift; selector config external |
| Rate limiting              | Medium     | Low    | Exponential backoff; respect rate headers        |
| Bot detection              | Medium     | High   | Electron fingerprint; human-like timing          |
| Session expiration         | Medium     | Low    | Auth state persistence; auto-login detection     |
| Long task timeouts         | Low        | Medium | Configurable timeouts; progress monitoring       |
| MFA challenges             | Low        | Medium | Window promotion; user intervention              |

---

### Status Tracking

| Milestone | Status     | Description                     |
| --------- | ---------- | ------------------------------- |
| C.0       | 🚧 Pending | GitHub connection setup         |
| C.1       | 🚧 Pending | Environment/workspace selection |
| C.2       | 🚧 Pending | Task submission                 |
| C.3       | 🚧 Pending | Progress monitoring             |
| C.4       | 🚧 Pending | Result review and PR creation   |
| C.5       | 🚧 Pending | Authentication handling         |

---

### References

- [Cloud-Automation.status.md](../Cloud-Automation.md) — Parent status file
- [ChatGPT.status.md](../../../../electron-app/src/main/browser-automation/adapters/docs/ChatGPT.status.md) — ChatGPT chat interface (for research queries)
- [Agent-Browser-Profiles.md](../../../../specs/Agent-Browsers/Agent-Browser-Profiles.md) — Profile specification
- [Codex Quickstart](https://developers.openai.com/codex/quickstart/) — Official getting started guide
- [Codex Web Documentation](https://developers.openai.com/codex/cloud/) — Cloud interface docs
- [DataCamp Codex Tutorial](https://www.datacamp.com/tutorial/openai-codex) — Step-by-step guide


---

Archived milestone status record. See the [Org successor](../../../../milestones/2026-11-19-Cloud-Sessions.milestones.org), [CODEX-M1](../../../../milestones/2026-12-14-Codex-Cloud-Environments.milestones.org), and the [migration inventory](../README.md).
