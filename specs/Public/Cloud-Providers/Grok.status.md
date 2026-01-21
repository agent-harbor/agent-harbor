### Overview

This document tracks the implementation of browser automation for xAI's Grok chat interface.

**Parent Document**: [Cloud-Automation.status.md](../Cloud-Automation.status.md)

**Current Status**: 🚧 Pending — Not yet started.

**Last Updated**: 2026-01-21

---

### Service Information

| Property       | Value                                             |
| -------------- | ------------------------------------------------- |
| Provider       | xAI                                               |
| Service Name   | Grok                                              |
| Domain         | `grok.com` (or `grok.x.ai`)                       |
| X Integration  | Also accessible via X.com                         |
| Grok Studio    | `x.ai/grok-studio`                                |
| Authentication | X (Twitter) account                               |
| Subscription   | SuperGrok, X Premium ($8/mo), X Premium+ ($16/mo) |

**Official Documentation:**

- [Grok Tutorial](https://docs.x.ai/docs/tutorial)
- [Grok Overview](https://docs.x.ai/docs/overview)
- [Grok 4 Announcement](https://x.ai/news/grok-4)
- [Grok Prompts](https://github.com/xai-org/grok-prompts)

---

### Key Features

- **Real-Time X Data**: Access to live X (Twitter) information
- **Web Search**: Integrated web search capabilities
- **Code Execution**: Python and JavaScript execution in sandbox
- **Grok 4 Code**: Optimized for coding with 20+ languages
- **200K Context Window**: Large context for comprehensive analysis
- **Grok Studio**: Collaborative workspace with Google Drive integration
- **MCP Support**: Connect to external MCP servers

---

### UI Workflow

Based on [official documentation](https://docs.x.ai/docs/tutorial):

```
ACCESSING GROK:
Option 1: grok.com (standalone)
Option 2: x.com → Grok button in sidebar
Option 3: Mobile apps (iOS/Android)

SUBMITTING A PROMPT:
1. Navigate to grok.com or access via X
2. Sign in with X account (if required)
3. Locate chat input at bottom
4. Type prompt in text field
5. Press Enter or click send button
6. Response streams in real-time

GROK STUDIO (coding workspace):
1. Navigate to x.ai/grok-studio
2. Create new project or open existing
3. Connect to Google Drive (optional)
4. Use collaborative canvas for code

TOOL USAGE:
- Web search: Automatically triggered or explicit
- Code execution: Request code to be run
- X data: Ask about recent posts/trends
- Image generation: Request image creation
```

---

### Use Cases

#### 1. Research Queries (Chat Interface)

For research integration in Long-Horizon Task Execution.

**CLI Command:**

```bash
ah chat submit --service grok \
  --browser-profile x-account \
  "How do I implement WebSocket streaming in Rust?"
```

#### 2. Real-Time Information

Grok's X integration provides access to current information.

**CLI Command:**

```bash
ah chat submit --service grok \
  --browser-profile x-account \
  "What are the latest discussions about Rust async runtimes on X?"
```

---

### Milestones

#### GR.0 Chat Prompt Submission (🚧 PENDING)

**Goal:** Automate prompt submission to Grok chat interface.

**Deliverables:**

- [ ] Navigate to grok.com
- [ ] Detect login state (X account)
- [ ] Locate chat input field
- [ ] Enter prompt text
- [ ] Click send button or press Enter

**UI Elements:**

| Element     | Selector Pattern                 | Notes           |
| ----------- | -------------------------------- | --------------- |
| Input field | `textarea` or `[role="textbox"]` | Main chat input |
| Send button | `button[aria-label="Send"]`      | Submit prompt   |
| New chat    | Conversation reset               | Start fresh     |

---

#### GR.1 Response Extraction (🚧 PENDING)

**Goal:** Detect response completion and extract text.

**Deliverables:**

- [ ] Detect response streaming state
- [ ] Wait for response completion
- [ ] Extract response text
- [ ] Handle tool outputs (code, search results)
- [ ] Handle image generation results

---

#### GR.2 Authentication Handling (🚧 PENDING)

**Goal:** Handle X account authentication.

**Deliverables:**

- [ ] Detect logged-in state
- [ ] Detect login required (X sign-in)
- [ ] Promote window for X authentication
- [ ] Handle session expiration

**Login Detection:**

| State            | Indicator            | Action             |
| ---------------- | -------------------- | ------------------ |
| Logged in        | User profile visible | Proceed            |
| Login required   | X sign-in button     | Promote window     |
| Premium required | Subscription prompt  | Error with message |

---

### Login Verification (M0.V)

This section defines how to verify that the Grok profile has a valid authenticated session.

#### Verification Selectors

| Purpose                         | Selector                                                | Expected State         |
| ------------------------------- | ------------------------------------------------------- | ---------------------- |
| X profile indicator (logged in) | `img[src*="pbs.twimg.com"], [data-testid="UserAvatar"]` | Visible                |
| Sign in button (not logged in)  | `a[href*="x.com/login"], button:has-text("Sign in")`    | Not visible            |
| Chat input (session valid)      | `textarea, [role="textbox"]`                            | Enabled and accessible |
| Settings access                 | Profile menu → Settings                                 | Accessible             |

#### Non-Destructive Verification Actions

**Primary Check:** Navigate to grok.com and verify X profile is visible.

```typescript
// Verification for Grok login
const grokCheck: LoginCheck = {
  service: 'Grok',
  profilePath: '~/.local/share/agent-browser-profiles/grok-main/browsers/chromium',
  url: 'https://grok.com',
  verifySteps: [
    { action: 'wait', selector: 'body', timeout: 5000 },
    {
      action: 'check',
      selector: 'img[src*="pbs.twimg.com"], [data-testid="UserAvatar"]',
      expected: 'visible',
    },
    {
      action: 'check',
      selector: 'a[href*="login"], button:has-text("Sign in")',
      expected: 'not_visible',
    },
  ],
};
```

**Secondary Check:** Verify chat input is accessible.

1. Navigate to grok.com
2. Look for chat input at bottom of screen
3. Verify input is enabled (not disabled/read-only)
4. Confirm send button is present

#### Session Verification

Grok uses X (Twitter) authentication:

1. Navigate to grok.com
2. Check for X profile avatar in UI
3. Verify chat interface loads properly
4. Check that input accepts text

**Note:** Grok doesn't have a traditional chat history export. The X account connection means:

- Profile avatar from X indicates login
- Chat history may be tied to X account
- Session shares X authentication state

**X Integration:** If using grok via x.com:

1. Navigate to x.com
2. Look for Grok button in sidebar
3. Click to access Grok
4. Same profile avatar verification applies

---

### Configuration

```toml
# ah.toml

[cloud_automation.grok]
# Browser profile for Grok automation
browser_profile = "x-account"

# Response timeout (seconds)
timeout = 120

# Access point preference
access_point = "grok.com"  # or "x.com"
```

---

### CLI Commands

```bash
# Submit prompt to Grok
ah chat submit --service grok \
  --browser-profile x-account \
  --timeout 120 \
  "Explain the actor model in concurrent programming"

# With real-time X data
ah chat submit --service grok \
  --browser-profile x-account \
  "What are developers saying about Rust 2024 edition on X?"
```

---

### Status Tracking

| Milestone | Status     | Description             |
| --------- | ---------- | ----------------------- |
| GR.0      | 🚧 Pending | Chat prompt submission  |
| GR.1      | 🚧 Pending | Response extraction     |
| GR.2      | 🚧 Pending | Authentication handling |

---

### References

- [Cloud-Automation.status.md](../Cloud-Automation.status.md) — Parent status file
- [Grok Tutorial](https://docs.x.ai/docs/tutorial) — Official getting started
- [Grok Prompts](https://github.com/xai-org/grok-prompts) — Community prompts
- [Grok Overview](https://docs.x.ai/docs/overview) — Platform overview
