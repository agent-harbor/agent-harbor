### Overview

This document tracks the implementation of browser automation for Google Gemini's chat interface.

**Parent Document**: [Cloud-Automation.status.md](../Cloud-Automation.status.md)

**Current Status**: 🚧 Pending — Not yet started.

**Last Updated**: 2026-01-21

---

### Service Information

| Property       | Value                                            |
| -------------- | ------------------------------------------------ |
| Provider       | Google                                           |
| Service Name   | Gemini                                           |
| Domain         | `gemini.google.com`                              |
| Code Assist    | `codeassist.google`                              |
| Authentication | Google account                                   |
| Subscription   | Free, One AI Premium ($19.99/mo with Google One) |

**Official Documentation:**

- [How to Use Google Gemini](https://www.spurnow.com/en/blogs/how-to-use-google-gemini)
- [Gemini Prompting Guide](https://cloud.google.com/gemini-enterprise/resources/prompt-guide)
- [Getting Started with Gemini](https://www.promptingguide.ai/models/gemini)
- [Zapier Gemini Guide](https://zapier.com/blog/how-to-use-google-gemini/)

---

### Key Features

- **Free Access**: Available with Google account
- **Model Selection**: Flash (fast) vs Pro (complex reasoning)
- **Deep Research**: Combs through hundreds of sources for comprehensive answers
- **Multimodal**: Text, images, voice input
- **Fact-Check**: Built-in verification with citations
- **Response Variants**: Multiple response options to choose from

---

### UI Workflow

Based on [user guides](https://www.spurnow.com/en/blogs/how-to-use-google-gemini):

```
ACCESSING GEMINI:
1. Navigate to gemini.google.com
2. Sign in with Google account (if not already)
3. Chat interface loads with input at bottom

SUBMITTING A PROMPT:
1. Locate text input field ("Enter a prompt here...")
2. Type your question or request
3. Press Enter or click paper plane icon
4. Response streams in real-time

MODEL SELECTION (optional):
1. Look for model dropdown at top of interface
2. Select model:
   - "Flash" - faster, lighter
   - "Pro" - better reasoning
3. Model affects response quality/speed

DEEP RESEARCH (for comprehensive research):
1. Click "Tools" in message bar
2. Select "Deep Research"
3. Enter research prompt
4. Gemini searches hundreds of sources
5. Returns comprehensive answer with citations

RESPONSE ACTIONS:
- Click "Redo" for fresh response
- Cycle through response variants
- Use fact-check feature for verification
- Copy or share response

MULTIMODAL INPUT:
- Click image icon to upload image
- Click microphone for voice input
- Attach files for analysis
```

---

### Use Cases

#### 1. Research Queries (Chat Interface)

Primary use case for Long-Horizon Task Execution research agent.

**CLI Command:**

```bash
ah chat submit --service gemini \
  --browser-profile google-work \
  "How do I implement rate limiting in Rust using tower middleware?"
```

#### 2. Deep Research

For comprehensive research with citations.

**CLI Command:**

```bash
ah chat submit --service gemini \
  --browser-profile google-work \
  --deep-research \
  "Compare different approaches to distributed consensus algorithms"
```

---

### Milestones

#### G.0 Chat Prompt Submission (🚧 PENDING)

**Goal:** Automate prompt submission to Gemini chat interface.

**Deliverables:**

- [ ] Navigate to gemini.google.com
- [ ] Detect login state
- [ ] Locate chat input field
- [ ] Enter prompt text
- [ ] Click send button or press Enter
- [ ] Handle model selection (optional)

**UI Elements:**

| Element        | Selector Pattern                                   | Notes                    |
| -------------- | -------------------------------------------------- | ------------------------ |
| Input field    | `[aria-label="Enter a prompt here"]` or `textarea` | Main input               |
| Send button    | `button[aria-label="Send"]` or paper plane icon    | Submit prompt            |
| Model selector | Top dropdown                                       | Optional model selection |
| New chat       | New conversation button                            | Reset context            |

---

#### G.1 Response Extraction (🚧 PENDING)

**Goal:** Detect response completion and extract text.

**Deliverables:**

- [ ] Detect response streaming state
- [ ] Wait for response completion
- [ ] Extract response text
- [ ] Handle markdown formatting
- [ ] Handle response variants

**Response Elements:**

| Element             | Description         | Notes             |
| ------------------- | ------------------- | ----------------- |
| Response container  | Main response area  | Contains markdown |
| Streaming indicator | Animation/spinner   | While generating  |
| Redo button         | Regenerate response | After completion  |
| Variants selector   | Multiple responses  | If available      |

---

#### G.2 Deep Research Mode (🚧 PENDING)

**Goal:** Automate Deep Research queries.

**Deliverables:**

- [ ] Locate "Tools" menu
- [ ] Select "Deep Research" option
- [ ] Submit research prompt
- [ ] Wait for extended processing
- [ ] Extract research report with citations

**Deep Research Flow:**

```
1. Click Tools → Deep Research
2. Enter comprehensive research prompt
3. Gemini searches multiple sources (may take minutes)
4. Returns detailed report with citations
5. Extract report and source links
```

---

#### G.3 Authentication Handling (🚧 PENDING)

**Goal:** Handle Google account authentication.

**Deliverables:**

- [ ] Detect logged-in state
- [ ] Detect login required
- [ ] Promote window for Google sign-in
- [ ] Handle session expiration

---

### Login Verification (M0.V)

This section defines how to verify that the Gemini profile has a valid authenticated session.

#### Verification Selectors

| Purpose                        | Selector                                                        | Expected State |
| ------------------------------ | --------------------------------------------------------------- | -------------- |
| Google avatar (logged in)      | `img[src*="googleusercontent"], [aria-label*="Google Account"]` | Visible        |
| Sign in button (not logged in) | `a[href*="accounts.google"], button:has-text("Sign in")`        | Not visible    |
| Chat history sidebar           | `.conversation-list, [aria-label="Recent chats"]`               | Accessible     |
| New chat button                | `button:has-text("New chat")`                                   | Enabled        |

#### Non-Destructive Verification Actions

**Primary Check:** Navigate to gemini.google.com and verify Google avatar is visible.

```typescript
// Verification for Gemini login
const geminiCheck: LoginCheck = {
  service: 'Gemini',
  profilePath: '~/.local/share/agent-browser-profiles/gemini-main/browsers/chromium',
  url: 'https://gemini.google.com',
  verifySteps: [
    { action: 'wait', selector: 'body', timeout: 5000 },
    {
      action: 'check',
      selector: 'img[src*="googleusercontent"], [aria-label*="Google Account"]',
      expected: 'visible',
    },
    { action: 'check', selector: 'a[href*="accounts.google.com/signin"]', expected: 'not_visible' },
  ],
};
```

**Secondary Check:** Access chat history to verify session.

1. Navigate to gemini.google.com
2. Look for chat history in left sidebar
3. Verify previous conversations visible (if any)
4. Confirm can access "Recent" or "Starred" tabs

#### Chat History Verification

Gemini shows chat history in the sidebar:

1. Navigate to gemini.google.com
2. Check left sidebar for conversation list
3. Verify sidebar expands and shows history
4. Check for "Recent chats" section

**Note:** Google Gemini doesn't have a dedicated export feature like ChatGPT. Verification relies on:

- Google account avatar visibility
- Chat history sidebar access
- Ability to start new chat

**Google Takeout Alternative:** Users can export Gemini data via Google Takeout (takeout.google.com), but this is external to the Gemini UI and not suitable for automated verification.

---

### Configuration

```toml
# ah.toml

[cloud_automation.gemini]
# Browser profile for Gemini automation
browser_profile = "google-work"

# Default model (optional)
model = "pro"  # or "flash"

# Response timeout (seconds)
timeout = 120

# Deep research timeout (longer)
deep_research_timeout = 600
```

---

### CLI Commands

```bash
# Submit prompt to Gemini
ah chat submit --service gemini \
  --browser-profile google-work \
  --timeout 120 \
  "Explain the differences between async/await and threads in Rust"

# Deep research mode
ah chat submit --service gemini \
  --browser-profile google-work \
  --deep-research \
  --timeout 600 \
  "Research best practices for implementing OAuth2 in web applications"
```

---

### Status Tracking

| Milestone | Status     | Description             |
| --------- | ---------- | ----------------------- |
| G.0       | 🚧 Pending | Chat prompt submission  |
| G.1       | 🚧 Pending | Response extraction     |
| G.2       | 🚧 Pending | Deep Research mode      |
| G.3       | 🚧 Pending | Authentication handling |

---

### References

- [Cloud-Automation.status.md](../Cloud-Automation.status.md) — Parent status file
- [Gemini](https://gemini.google.com/) — Official site
- [Zapier Guide](https://zapier.com/blog/how-to-use-google-gemini/) — Step-by-step tutorial
- [Prompting Guide](https://www.promptingguide.ai/models/gemini) — Best practices
