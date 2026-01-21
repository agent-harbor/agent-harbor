### Overview

This document tracks the implementation of browser automation for OpenAI's ChatGPT platform, including:

1. **Regular ChatGPT Chat Interface** — For research queries in [Long-Horizon Task Execution](../Long-Horizon-Task-Execution.md)
2. **OpenAI Codex** — Cloud coding agent accessible at chatgpt.com/codex

**Parent Document**: [Cloud-Automation.status.md](../Cloud-Automation.status.md)

**Current Status**: 🚧 Pending — Adapter stub exists, real provider flows not implemented.

**Last Updated**: 2026-01-21

---

### Service Information

| Property       | Value                                                         |
| -------------- | ------------------------------------------------------------- |
| Provider       | OpenAI                                                        |
| Service Name   | ChatGPT / Codex                                               |
| Chat Domain    | `chatgpt.com`                                                 |
| Codex Domain   | `chatgpt.com/codex`                                           |
| Settings       | `chatgpt.com/codex/settings/environments`                     |
| Authentication | OpenAI account (email/password, Google, Microsoft, Apple SSO) |
| Subscription   | Plus ($20/mo), Pro ($200/mo), Team, Enterprise                |

**Official Documentation:**

- [Codex Quickstart](https://developers.openai.com/codex/quickstart/)
- [Codex Web](https://developers.openai.com/codex/cloud/)
- [Codex CLI](https://developers.openai.com/codex/cli/)
- [Using Codex with ChatGPT Plan](https://help.openai.com/en/articles/11369540-using-codex-with-your-chatgpt-plan)

---

### Part 1: Regular ChatGPT Chat Interface

Used by the research agent in Long-Horizon Task Execution to query ChatGPT for solutions when the implementation agent encounters technical difficulties.

#### UI Workflow (Chat)

```
1. Navigate to chatgpt.com
2. If not logged in:
   - Login form appears
   - Enter credentials or SSO
   - Complete MFA if required
3. Once logged in:
   - Chat interface loads with sidebar
   - Input textarea at bottom
   - Optional: Click "New chat" button for fresh conversation
4. Submit prompt:
   - Type in textarea [data-testid="prompt-textarea"]
   - Click send button [data-testid="send-button"] or press Enter
5. Wait for response:
   - Stop button appears while generating [data-testid="stop-button"]
   - Response streams in markdown container
   - Stop button disappears when complete
6. Extract response:
   - Find last assistant message [data-message-author-role="assistant"]
   - Extract markdown content from .markdown class
```

#### Milestones (Chat Interface)

##### C.0 Chat Prompt Submission (🚧 PENDING)

**Goal:** Automate prompt submission to the ChatGPT chat interface.

**Deliverables:**

- [ ] Navigate to chatgpt.com
- [ ] Detect login state (logged in vs. login required)
- [ ] If logged in: locate chat input textarea
- [ ] Fill textarea with prompt text
- [ ] Click send button to submit
- [ ] Handle "New chat" flow for fresh conversations

**Selectors:**

| Element     | Primary Selector                  | Fallback                    | Notes                       |
| ----------- | --------------------------------- | --------------------------- | --------------------------- |
| Chat input  | `[data-testid="prompt-textarea"]` | `#prompt-textarea`          | Main chat textarea          |
| Send button | `[data-testid="send-button"]`     | `button[aria-label="Send"]` | May be disabled until input |
| New chat    | `[data-testid="new-chat-button"]` | —                           | Starts fresh conversation   |

**Success Criteria:**

- [ ] Mock page accepts prompt via textarea
- [ ] Send button click initiates submission
- [ ] New chat button resets conversation state

---

##### C.1 Chat Response Extraction (🚧 PENDING)

**Goal:** Detect response completion and extract the response text.

**Deliverables:**

- [ ] Detect streaming state (stop button visible)
- [ ] Wait for streaming to complete (stop button disappears)
- [ ] Locate the last assistant message
- [ ] Extract markdown content preserving formatting
- [ ] Handle timeout for long responses

**Selectors:**

| Element           | Primary Selector                         | Fallback      | Notes                            |
| ----------------- | ---------------------------------------- | ------------- | -------------------------------- |
| Stop button       | `[data-testid="stop-button"]`            | —             | Visible while generating         |
| Assistant message | `[data-message-author-role="assistant"]` | `.agent-turn` | Container for assistant response |
| Markdown content  | `.markdown`                              | `.prose`      | Rendered response text           |
| Message list      | `[data-testid="conversation-turn"]`      | —             | All conversation turns           |

**Streaming Detection Logic:**

```
1. After submit, wait for stop button to appear (max 5s)
2. While stop button visible:
   - Response is streaming
   - Optionally capture incremental text
3. When stop button disappears:
   - Response complete
   - Extract final text
4. If stop button never appears within timeout:
   - Check if response already complete
   - Or handle as error
```

**Success Criteria:**

- [ ] Streaming state correctly detected
- [ ] Response extraction works with markdown formatting
- [ ] Timeout triggers after configurable duration (default: 120s)

---

### Part 2: OpenAI Codex (Coding Agent)

Cloud coding agent for automated software development tasks.

#### UI Workflow (Codex)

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

#### Milestones (Codex)

##### C.2 GitHub Connection Setup (🚧 PENDING)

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

##### C.3 Environment/Workspace Selection (🚧 PENDING)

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

##### C.4 Task Submission (🚧 PENDING)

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

##### C.5 Progress Monitoring (🚧 PENDING)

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

##### C.6 Result Review and PR Creation (🚧 PENDING)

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

##### C.7 Authentication Handling (🚧 PENDING)

**Goal:** Handle login state and authentication flows.

**Deliverables:**

- [ ] Detect logged-in state
- [ ] Detect login required state
- [ ] Promote window for user login
- [ ] Detect session expiration
- [ ] Handle MFA challenges

**Login Detection:**

| State           | Indicator                | Action                  |
| --------------- | ------------------------ | ----------------------- |
| Logged in       | User avatar/menu visible | Proceed with automation |
| Login required  | Login form visible       | Promote window          |
| Session expired | Redirect to login        | Promote window          |
| MFA required    | MFA input visible        | Promote window          |

---

### Mock Test Implementation

#### Mock Chat Page (`/chat/chatgpt`)

```html
<!-- tests/tools/mock-cloud-agent-service/pages/chat-chatgpt.html -->
<div id="chat-container">
  <div id="messages">
    <!-- Messages appear here -->
  </div>
  <div id="input-area">
    <textarea data-testid="prompt-textarea" placeholder="Message ChatGPT..."></textarea>
    <button data-testid="send-button" aria-label="Send">Send</button>
  </div>
  <button data-testid="stop-button" style="display: none;">Stop</button>
</div>
```

**Mock Behavior:**

1. On send click: show stop button, start streaming
2. Stream response chunks with delays
3. Hide stop button when complete
4. Add response to messages with `data-message-author-role="assistant"`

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

[cloud_automation.chatgpt]
# Browser profile for ChatGPT automation
browser_profile = "chatgpt-work"

# ChatGPT account username for profile discovery
username = "user@example.com"

# Timeout for chat responses (seconds)
chat_timeout = 120

# Timeout for Codex tasks (seconds)
codex_timeout = 1800  # 30 minutes

[cloud_automation.chatgpt.codex]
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
# Submit prompt to ChatGPT chat interface
ah chat submit --service chatgpt \
  --browser-profile chatgpt-work \
  --timeout 120 \
  "Explain how to implement rate limiting in Rust"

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
  "description": "Work ChatGPT account for automation",
  "createdAt": "2026-01-21T12:00:00Z",
  "updatedAt": "2026-01-21T12:00:00Z",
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
2. Run automation with `--show` flag to complete initial login
3. Complete OAuth/MFA in the visible browser window
4. Authentication state persists in profile

---

### Login Verification (M0.V)

This section defines how to verify that the ChatGPT profile has a valid authenticated session.

#### Verification Selectors

| Purpose                      | Selector                                           | Expected State |
| ---------------------------- | -------------------------------------------------- | -------------- |
| User avatar (logged in)      | `img[alt*="User"], [data-testid="profile-button"]` | Visible        |
| Login prompt (not logged in) | `[data-testid="login-button"], a[href*="auth"]`    | Not visible    |
| Settings access              | `[data-testid="profile-button"]` → Settings link   | Accessible     |
| Chat history sidebar         | `.conversation-list, [data-testid="chat-history"]` | Contains items |

#### Non-Destructive Verification Actions

**Primary Check:** Navigate to chatgpt.com and verify user avatar is visible.

```typescript
// Verification for ChatGPT login
const chatgptCheck: LoginCheck = {
  service: 'ChatGPT',
  profilePath: '~/.local/share/agent-browser-profiles/chatgpt-main/browsers/chromium',
  url: 'https://chatgpt.com',
  verifySteps: [
    { action: 'wait', selector: 'body', timeout: 5000 },
    {
      action: 'check',
      selector: '[data-testid="profile-button"], img[alt*="User"]',
      expected: 'visible',
    },
    { action: 'check', selector: '[data-testid="login-button"]', expected: 'not_visible' },
  ],
};
```

**Secondary Check:** Access settings to verify full account access.

1. Click profile button (top-right avatar)
2. Click "Settings" in dropdown menu
3. Verify settings panel loads
4. Confirm account email visible

#### Chat History Export (Verification Method)

Triggering a chat history export (without downloading) confirms full account access:

1. Navigate to chatgpt.com
2. Click profile menu (avatar)
3. Select "Settings"
4. Navigate to "Data Controls"
5. Look for "Export data" button (don't click unless actually exporting)

**Export verification selector:**

```
[data-testid="settings-panel"] button:has-text("Export")
```

**Note:** Actual export sends a zip file to the user's email. For verification, we only confirm the button is accessible.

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
| C.0       | 🚧 Pending | Chat prompt submission          |
| C.1       | 🚧 Pending | Chat response extraction        |
| C.2       | 🚧 Pending | GitHub connection setup         |
| C.3       | 🚧 Pending | Environment/workspace selection |
| C.4       | 🚧 Pending | Task submission                 |
| C.5       | 🚧 Pending | Progress monitoring             |
| C.6       | 🚧 Pending | Result review and PR creation   |
| C.7       | 🚧 Pending | Authentication handling         |

---

### References

- [Cloud-Automation.status.md](../Cloud-Automation.status.md) — Parent status file
- [Agent-Browser-Profiles.md](../Agent-Browsers/Agent-Browser-Profiles.md) — Profile specification
- [Long-Horizon-Task-Execution.md](../Long-Horizon-Task-Execution.md) — Research integration
- [Codex Quickstart](https://developers.openai.com/codex/quickstart/) — Official getting started guide
- [Codex Web Documentation](https://developers.openai.com/codex/cloud/) — Cloud interface docs
- [DataCamp Codex Tutorial](https://www.datacamp.com/tutorial/openai-codex) — Step-by-step guide
