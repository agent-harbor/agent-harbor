# DeepSeek Chat Adapter Design

## Service Information

- **Service**: DeepSeek Chat
- **Domain**: chat.deepseek.com
- **Type**: Chat Service (research workflows)
- **Provider**: DeepSeek AI
- **Authentication**: Email/OAuth
- **Last Updated**: 2026-01-25

## Historical scope

> Archived design from 2026-01-25. The [migration inventory](../../../../../../docs/archive/milestone-status/adapters.md#deepseek) links to the active plan. All observations, prerequisites and checklists below describe the original proposal.

## Overview

DeepSeek is a Chinese AI company offering chat-based AI services. This adapter enables automation of the DeepSeek chat interface for research workflows in Long-Horizon Task Execution.

## Prerequisites

- [ ] M0.L: Manual login completed for DeepSeek
- [ ] M0.V: Login verification passing
- [ ] DOM structure investigation completed

## Implementation Milestones

### M-DeepSeek-0: Login Verification (🚧 PENDING)

**Goal**: Verify that authentication persists across sessions.

**Selectors to discover**:

- Logged-in indicator (e.g., user avatar, email, settings menu)
- Main navigation elements

**Test**: `test_deepseek_login_verification`

**Acceptance**:

- [ ] Selector identified for logged-in state
- [ ] Automated verification script works
- [ ] Login persists across browser restarts

---

### M-DeepSeek-1: Chat History Listing (🚧 PENDING)

**Goal**: Extract list of existing chats from sidebar or menu.

**Selectors to discover**:

- Chat list container (sidebar, menu, dialog)
- Chat link pattern (href format)
- Chat title elements
- Infinite scroll triggers (if any)

**Test**: `test_deepseek_list_chats`

**Acceptance**:

- [ ] Chat links extracted successfully
- [ ] Chat IDs parsed from URLs
- [ ] Infinite scroll handled (if applicable)
- [ ] Returns `Vec<ChatMetadata>`

---

### M-DeepSeek-2: Load Chat Messages (🚧 PENDING)

**Goal**: Navigate to a chat and extract message history.

**Selectors to discover**:

- User message containers
- Assistant message containers
- Message content elements
- Timestamp elements (if available)

**Test**: `test_deepseek_load_chat_messages`

**Acceptance**:

- [ ] Messages extracted in correct order
- [ ] User/assistant roles correctly identified
- [ ] Markdown formatting preserved
- [ ] Returns `Vec<ChatMessage>`

---

### M-DeepSeek-3: New Chat Creation (🚧 PENDING)

**Goal**: Create a new chat session.

**Selectors to discover**:

- New chat button/link
- Chat input field
- Initial page load indicators

**Test**: `test_deepseek_new_chat`

**Acceptance**:

- [ ] New chat created successfully
- [ ] Input field ready for prompt
- [ ] Chat URL/ID obtained

---

### M-DeepSeek-4: Prompt Submission (🚧 PENDING)

**Goal**: Submit a prompt and receive non-streamed response.

**Selectors to discover**:

- Input textarea
- Submit button
- Stop button (for streaming detection)
- Response completion indicator

**Test**: `test_deepseek_submit_prompt`

**Acceptance**:

- [ ] Prompt submitted successfully
- [ ] Response received
- [ ] Full response text extracted

---

### M-DeepSeek-5: Streaming Observation (🚧 PENDING)

**Goal**: Observe streaming response in real-time.

**Selectors to discover**:

- Response container for MutationObserver
- Streaming indicators
- Completion indicators

**Test**: `test_deepseek_streaming`

**Acceptance**:

- [ ] Stream events captured
- [ ] Incremental text deltas observed
- [ ] Completion detected
- [ ] Returns `AsyncGenerator<ChatStreamEvent>`

---

### M-DeepSeek-6: Model Selection (🚧 PENDING)

**Goal**: Switch between available models.

**Selectors to discover**:

- Model selector dropdown/menu
- Available model options
- Current model indicator

**Test**: `test_deepseek_model_selection`

**Acceptance**:

- [ ] Model list retrieved
- [ ] Model switched successfully
- [ ] Current model verified

---

### M-DeepSeek-7: DeepThink Mode (🚧 PENDING)

**Goal**: Enable DeepThink mode and extract reasoning content.

**Selectors to discover**:

- DeepThink toggle (toggle before send)
- Thinking section container (collapsible "Thought for X seconds")
- Thinking content element
- Thinking duration/metadata

**Test**: `test_deepseek_deepthink`

**Acceptance**:

- [ ] DeepThink toggle identified and functional
- [ ] Thinking section detected (collapsed/expanded states)
- [ ] Thinking content extracted successfully
- [ ] Duration metadata captured ("Thought for X seconds")
- [ ] Two-part response structure handled (thinking + answer)

**DeepSeek-Specific Notes**:

- DeepThink appears as collapsible section with "Thought for X seconds" header
- Two-part response: thinking section + main answer
- Thinking duration is valuable metadata to preserve
- Must detect expanded/collapsed state

---

### M-DeepSeek-8: Web Search Integration (🚧 PENDING)

**Goal**: Enable web search and extract source citations.

**Selectors to discover**:

- Search toggle button (in compose area)
- Source citation elements
- Search result indicators
- Citation format/structure

**Test**: `test_deepseek_web_search`

**Acceptance**:

- [ ] Search toggle identified and functional
- [ ] Search activated successfully
- [ ] Source citations detected in response
- [ ] Citation format documented
- [ ] Search metadata extracted

**DeepSeek-Specific Notes**:

- Search toggle available before sending message
- Citation format needs investigation during extraction
- May differ from Gemini's numbered citations

---

### M-DeepSeek-9: File Upload (🚧 PENDING)

**Goal**: Upload files and detect file references in messages.

**Selectors to discover**:

- Upload button/area
- File attachment indicators
- File reference elements in messages
- Download buttons for AI-generated files

**Test**: `test_deepseek_file_upload`

**Acceptance**:

- [ ] Upload button identified
- [ ] File upload successful
- [ ] File references detected in user messages
- [ ] AI-generated files detected in responses
- [ ] File metadata extracted (name, size, type)

---

### M-DeepSeek-10: Message Editing & Branching (🚧 PENDING)

**Goal**: Test message editing behavior and branch creation.

**Selectors to discover**:

- Edit button for messages
- Edit scope (which messages can be edited)
- Branch navigation buttons (prev/next)
- Branch indicators

**Test**: `test_deepseek_message_editing`

**Acceptance**:

- [ ] Edit button functionality documented
- [ ] Edit scope determined (last message only vs. any message)
- [ ] Branch creation confirmed
- [ ] Branch navigation tested
- [ ] Branching behavior documented

**Investigation Needed**:

- Does DeepSeek support editing all messages or only the last one?
- Are branches created automatically on edit?
- Is there branch navigation UI?

---

### M-DeepSeek-11: Chat Export (🚧 PENDING)

**Goal**: Add DeepSeek support to Maildir-based chat export system.

**Architecture**: Uses Maildir format (new/, tmp/, cur/) for reliable state management.

**Requirements**:

- [ ] Implement `IChatServiceAdapter` for DeepSeek
  - `listChats(page)` - Discover all chats
  - `extractMessages(page, metadata)` - Extract messages from chat
- [ ] Add ServiceConfig entry with discovered selectors
- [ ] Document extraction pattern (custom elements, button proximity, data attributes, etc.)
- [ ] Handle infinite scroll (if applicable)
- [ ] Handle special UI (command menu, dialogs, etc.)

**Test**:

```bash
# Discovery phase
npx ts-node scripts/chat-sync.ts discover deepseek

# Download phase
npx ts-node scripts/chat-sync.ts download deepseek

# Or combined
npx ts-node scripts/chat-sync.ts sync deepseek --limit 3
```

**Acceptance**:

- [ ] Discovery finds all chats and adds to `new/`
- [ ] Download successfully extracts messages
- [ ] Messages preserve markdown formatting
- [ ] Chat exports in `cur/` match JSON schema
- [ ] Can resume interrupted downloads

**References**:

- Maildir architecture: `docs/Maildir-Chat-Export.md`
- Shared interfaces: `scripts/chat-export-interfaces.ts`
- Investigation guide: `docs/Chat-Export-Investigation-Guide.md`

---

### M-DeepSeek-Export-Incr: Incremental Updates

**Applicable**: ✅ Yes

**Requirements**:

- Track `messageCount` and `lastSyncedAt` in Maildir metadata
- Detect new messages in existing conversations
- Detect new conversation threads
- Support `--incremental` flag in chat-sync.ts

**References**: Phase 4 (M-Export-Incr-0 through M-Export-Incr-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

**DeepSeek-Specific Notes**:

- Chat history organized by month (2025-05, 2025-02, etc.) - useful for incremental sync
- URL pattern: `/a/chat/s/{uuid}` (unusual `s/` prefix)

---

### M-DeepSeek-Export-Files: File Attachments

**Applicable**: ✅ Yes (FileUpload feature supported)

**Requirements**:

- Download images, PDFs, documents from conversation messages
- Store in `attachments/{chatid}/` subdirectory
- Include attachment metadata (filename, path, type, size, URL) in JSON
- Handle inline images and document references

**Export Format**:

```typescript
interface DeepSeekAttachment {
  filename: string;
  path: string; // relative path in attachments/
  mimeType: string;
  size: number;
  uploadedAt?: string;
  isUserUpload: boolean; // true for user uploads, false for AI-generated
}
```

**References**: Phase 5 (M-Export-Files-0 through M-Export-Files-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-DeepSeek-Export-Canvas: Canvas/Artifacts

**Applicable**: ❌ No (DeepSeek does not have Canvas or Artifacts features)

Code appears inline in markdown, not in separate artifacts.

**References**: Phase 6 (M-Export-Canvas-0 through M-Export-Canvas-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-DeepSeek-Export-Thoughts: DeepThink Reasoning

**Applicable**: ✅ Yes (DeepThink feature supported)

**Requirements**:

- Extract DeepThink reasoning content from collapsible sections
- Capture thinking duration ("Thought for X seconds")
- Map to email headers (X-Reasoning, X-Thinking-Duration)
- Preserve two-part response structure (thinking + answer)

**Export Format**:

Maildir X-headers:

```
X-Reasoning: <extracted thinking content>
X-Thinking-Duration: 15 seconds
X-Thinking-Collapsed: false
```

**DeepSeek-Specific Notes**:

- DeepThink shows "Thought for X seconds" header
- Collapsible section contains reasoning
- Must detect expanded/collapsed state in UI
- Thinking duration is valuable performance metadata

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-DeepSeek-Export-Search: Web Search Sources

**Applicable**: ✅ Yes (Web Search toggle supported)

**Requirements**:

- Extract search source citations from responses
- Document citation format (needs investigation)
- Map to email headers (X-Sources, X-Search-Query)
- Link sources to specific claims in response

**Export Format**:

Maildir X-headers:

```
X-Search-Enabled: true
X-Sources: [{"url": "...", "title": "...", "snippet": "..."}]
```

**DeepSeek-Specific Notes**:

- Citation format needs investigation during extraction
- May differ from Gemini's numbered citations `[1][2]`
- Search toggle must be enabled before sending message

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md) (search sources bundled with thoughts)

---

### M-DeepSeek-Export-Branches: Message Edit Branches

**Applicable**: ⚠️ Needs Investigation (message editing behavior unknown)

**Requirements** (if supported):

- Track message edit history
- Implement email threading model (Message-ID, In-Reply-To, References)
- Store each message version as separate .eml file
- Create index.json with conversation tree structure
- Support multi-level branching

**Investigation Needed**:

- Does DeepSeek support message editing?
- What is the scope (last message only vs. any message)?
- Are branches created automatically on edit?
- Is there branch navigation UI?

**References**: Phase 8 (M-Export-Branches-0 through M-Export-Branches-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-DeepSeek-Export-Projects: Projects/Workspaces

**Applicable**: ❌ No (DeepSeek does not have native Projects support)

**Note**: DeepSeek does not have native Projects/workspace organization features as of Jan 2026. Only third-party Chrome extensions provide project-like organization. GitHub issue #535 has been filed requesting this feature. No implementation is planned until native support is added.

**References**: [AI-Chat-Services-Feature-Matrix.md](./AI-Chat-Services-Feature-Matrix.md) - Section 11

---

## Technical Notes

### Expected DOM Structure

_To be documented after investigation_

### Known Limitations

_To be documented after investigation_

### Anti-Detection Requirements

Like other chat services, DeepSeek likely uses Cloudflare or similar bot detection. Required flags:

```typescript
args: [
  '--disable-blink-features=AutomationControlled',
  '--disable-features=AutomationControlled',
  '--no-first-run',
  '--disable-infobars',
],
ignoreDefaultArgs: ['--enable-automation'],
```

---

## References

- [DeepSeek Official Site](https://chat.deepseek.com)
- [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)
