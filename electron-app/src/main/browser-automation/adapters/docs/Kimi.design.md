# Kimi Chat Adapter Design

## Service Information

- **Service**: Kimi Chat (月之暗面)
- **Domain**: kimi.moonshot.cn (Chinese) / kimi.ai (English)
- **Type**: Chat Service (research workflows)
- **Provider**: Moonshot AI (月之暗面)
- **Authentication**: Phone/WeChat/Email
- **Last Updated**: 2026-01-25

## Historical scope

> Archived design from 2026-01-25. The [migration inventory](../../../../../../docs/archive/milestone-status/adapters.md#kimi) links to the active plan. All observations, prerequisites and checklists below describe the original proposal.

## Overview

Kimi is a Chinese AI assistant with long-context capabilities (up to 200k tokens). This adapter enables automation of the Kimi chat interface for research workflows in Long-Horizon Task Execution.

## Prerequisites

- [ ] M0.L: Manual login completed for Kimi
- [ ] M0.V: Login verification passing
- [ ] DOM structure investigation completed
- [ ] Language preference determined (Chinese vs English interface)

## Implementation Milestones

### M-Kimi-0: Login Verification (🚧 PENDING)

**Goal**: Verify that authentication persists across sessions.

**Selectors to discover**:

- Logged-in indicator (e.g., user avatar, phone number, settings menu)
- Main navigation elements
- Language switching (if applicable)

**Test**: `test_kimi_login_verification`

**Acceptance**:

- [ ] Selector identified for logged-in state
- [ ] Automated verification script works
- [ ] Login persists across browser restarts
- [ ] Language preference handled

---

### M-Kimi-1: Chat History Listing (🚧 PENDING)

**Goal**: Extract list of existing chats from sidebar or menu.

**Selectors to discover**:

- Chat list container (sidebar, menu, dialog)
- Chat link pattern (href format)
- Chat title elements
- Infinite scroll triggers (if any)

**Test**: `test_kimi_list_chats`

**Acceptance**:

- [ ] Chat links extracted successfully
- [ ] Chat IDs parsed from URLs
- [ ] Infinite scroll handled (if applicable)
- [ ] Returns `Vec<ChatMetadata>`

---

### M-Kimi-2: Load Chat Messages (🚧 PENDING)

**Goal**: Navigate to a chat and extract message history.

**Selectors to discover**:

- User message containers
- Assistant message containers
- Message content elements
- Timestamp elements (if available)
- Long-context indicators

**Test**: `test_kimi_load_chat_messages`

**Acceptance**:

- [ ] Messages extracted in correct order
- [ ] User/assistant roles correctly identified
- [ ] Markdown formatting preserved
- [ ] Long messages handled correctly
- [ ] Returns `Vec<ChatMessage>`

---

### M-Kimi-3: New Chat Creation (🚧 PENDING)

**Goal**: Create a new chat session.

**Selectors to discover**:

- New chat button/link
- Chat input field
- Initial page load indicators

**Test**: `test_kimi_new_chat`

**Acceptance**:

- [ ] New chat created successfully
- [ ] Input field ready for prompt
- [ ] Chat URL/ID obtained

---

### M-Kimi-4: Prompt Submission (🚧 PENDING)

**Goal**: Submit a prompt and receive non-streamed response.

**Selectors to discover**:

- Input textarea
- Submit button
- Stop button (for streaming detection)
- Response completion indicator

**Test**: `test_kimi_submit_prompt`

**Acceptance**:

- [ ] Prompt submitted successfully
- [ ] Response received
- [ ] Full response text extracted
- [ ] Long responses handled

---

### M-Kimi-5: Streaming Observation (🚧 PENDING)

**Goal**: Observe streaming response in real-time.

**Selectors to discover**:

- Response container for MutationObserver
- Streaming indicators
- Completion indicators

**Test**: `test_kimi_streaming`

**Acceptance**:

- [ ] Stream events captured
- [ ] Incremental text deltas observed
- [ ] Completion detected
- [ ] Returns `AsyncGenerator<ChatStreamEvent>`

---

### M-Kimi-6: Model/Context Selection (🚧 PENDING)

**Goal**: Switch between available models or context lengths.

**Selectors to discover**:

- Model/context selector
- Available options (e.g., 8k, 128k, 200k context)
- Current selection indicator

**Test**: `test_kimi_model_selection`

**Acceptance**:

- [ ] Context lengths listed
- [ ] Context switched successfully
- [ ] Current selection verified

---

### M-Kimi-7: K2 Thinking Mode (🚧 PENDING)

**Goal**: Switch to K2 Thinking model and extract reasoning content.

**Selectors to discover**:

- Model selector (K2 vs K2 Thinking)
- Thinking content container
- Thinking section indicators (collapsible or inline)

**Test**: `test_kimi_k2_thinking`

**Acceptance**:

- [ ] K2 Thinking model selected successfully
- [ ] Reasoning content detected in responses
- [ ] Thinking format documented (inline vs. collapsible)
- [ ] Thinking content extracted

**Kimi-Specific Notes**:

- K2 Thinking is a separate model, not a toggle
- "Thinking Agent" - decides when to reason vs. act
- More fluid tool integration than strict mode separation
- Reasoning may appear inline or in separate section

---

### M-Kimi-8: Researcher Mode (🚧 PENDING)

**Goal**: Test Researcher mode to determine if it's multi-step research like Gemini.

**Selectors to discover**:

- Researcher mode selector
- Research plan container (if multi-step)
- Research progress indicators
- Source citation elements
- Final report structure

**Test**: `test_kimi_researcher_mode`

**Acceptance**:

- [ ] Researcher mode activated
- [ ] Process documented (multi-step vs. enhanced prompting)
- [ ] Output format captured
- [ ] Source citations extracted (if applicable)
- [ ] Research plan preserved (if multi-step)

**Investigation Needed**:

- Is Kimi Researcher mode multi-step like Gemini Deep Research?
- Does it create a research plan before executing?
- Are intermediate steps visible?
- What is the final output format?

**Kimi-Specific Notes**:

- Long-context support (200k tokens) useful for research
- May leverage web page analysis capabilities

---

### M-Kimi-9: Web Search & URL Analysis (🚧 PENDING)

**Goal**: Enable web search and test URL analysis capabilities.

**Selectors to discover**:

- Web search toggle
- URL input/analysis feature
- Source citation elements
- Citation format/structure
- Web page analysis indicators

**Test**: `test_kimi_web_search`

**Acceptance**:

- [ ] Web search toggle identified and functional
- [ ] URL analysis tested
- [ ] Source citations extracted
- [ ] Citation format documented
- [ ] Web page analysis citations preserved

**Kimi-Specific Notes**:

- Long-context (200k tokens) enables full web page analysis
- Web page citations should be extracted as sources
- May analyze entire documents/pages inline

---

### M-Kimi-10: File Upload & Document Analysis (🚧 PENDING)

**Goal**: Upload files (PDF, DOCX, etc.) and detect file references in messages.

**Selectors to discover**:

- Upload button ("Add files & photos")
- File attachment indicators
- File reference elements in messages
- Download buttons for AI-generated files

**Test**: `test_kimi_file_upload`

**Acceptance**:

- [ ] Upload button identified
- [ ] File upload successful (PDF, DOCX, TXT, images)
- [ ] File references detected in user messages
- [ ] Document analysis results captured
- [ ] File metadata extracted

**Kimi-Specific Notes**:

- Supports document analysis (PDF, DOCX, TXT)
- Long-context (200k tokens) handles large documents
- "Add files & photos" button in UI

---

### M-Kimi-11: Special Modes (🚧 PENDING)

**Goal**: Test special modes (Slides, Kimi Code, OK Computer) to determine output structure.

**Modes to investigate**:

- **Slides**: Presentation generation (potentially artifact-like?)
- **Kimi Code**: Code mode (potentially artifact-like?)
- **OK Computer**: Special mode (unclear purpose)

**Selectors to discover**:

- Mode selector/switcher
- Mode-specific UI elements
- Output containers (artifacts, slides, etc.)
- Download/export buttons

**Test**: `test_kimi_special_modes`

**Acceptance**:

- [ ] All modes activated successfully
- [ ] Output format documented for each mode
- [ ] Artifact-like features identified (if any)
- [ ] Mode-specific metadata captured

**Investigation Needed**:

- Does Slides mode create artifact-like presentations?
- Does Kimi Code create artifact-like code containers?
- What does OK Computer mode do?
- Are outputs downloadable?

---

### M-Kimi-12: Message Editing & Branching (🚧 PENDING)

**Goal**: Test message editing behavior and branch creation.

**Selectors to discover**:

- Edit button for messages
- Edit scope (which messages can be edited)
- Branch navigation buttons (prev/next)
- Branch indicators

**Test**: `test_kimi_message_editing`

**Acceptance**:

- [ ] Edit button functionality documented
- [ ] Edit scope determined (last message only vs. any message)
- [ ] Branch creation confirmed
- [ ] Branch navigation tested
- [ ] Branching behavior documented

**Investigation Needed**:

- Edit button was observed - what is the scope?
- Are branches created automatically on edit?
- Is there branch navigation UI?

---

### M-Kimi-13: Chat Export (🚧 PENDING)

**Goal**: Add Kimi support to Maildir-based chat export system.

**Architecture**: Uses Maildir format (new/, tmp/, cur/) for reliable state management.

**Requirements**:

- [ ] Implement `IChatServiceAdapter` for Kimi
  - `listChats(page)` - Discover all chats
  - `extractMessages(page, metadata)` - Extract messages from chat
- [ ] Add ServiceConfig entry with discovered selectors
- [ ] Document extraction pattern (custom elements, button proximity, data attributes, etc.)
- [ ] Handle Chinese/English interface detection
- [ ] Handle infinite scroll (if applicable)
- [ ] Handle long-context messages (up to 200k tokens)
- [ ] Ensure Chinese character preservation

**Test**:

```bash
# Discovery phase
npx ts-node scripts/chat-sync.ts discover kimi

# Download phase
npx ts-node scripts/chat-sync.ts download kimi

# Or combined
npx ts-node scripts/chat-sync.ts sync kimi --limit 3
```

**Acceptance**:

- [ ] Discovery finds all chats and adds to `new/`
- [ ] Download successfully extracts messages
- [ ] Chinese characters preserved correctly in UTF-8
- [ ] Long messages (>10k tokens) handled correctly
- [ ] Messages preserve markdown formatting
- [ ] Chat exports in `cur/` match JSON schema
- [ ] Can resume interrupted downloads

**References**:

- Maildir architecture: `docs/Maildir-Chat-Export.md`
- Shared interfaces: `scripts/chat-export-interfaces.ts`
- Investigation guide: `docs/Chat-Export-Investigation-Guide.md`

---

### M-Kimi-Export-Incr: Incremental Updates

**Applicable**: ✅ Yes

**Requirements**:

- Track `messageCount` and `lastSyncedAt` in Maildir metadata
- Detect new messages in existing conversations
- Detect new conversation threads
- Support `--incremental` flag in chat-sync.ts

**References**: Phase 4 (M-Export-Incr-0 through M-Export-Incr-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Kimi-Export-Files: File Attachments

**Applicable**: ✅ Yes (FileUpload feature supported - PDF, DOCX, TXT, images)

**Requirements**:

- Download images, PDFs, DOCX, TXT from conversation messages
- Store in `attachments/{chatid}/` subdirectory
- Include attachment metadata (filename, path, type, size, URL) in JSON
- Handle inline images and document references
- Preserve long documents (up to 200k tokens)

**Export Format**:

```typescript
interface KimiAttachment {
  filename: string;
  path: string; // relative path in attachments/
  mimeType: string;
  size: number;
  uploadedAt?: string;
  isUserUpload: boolean;
  documentAnalysis?: string; // summary of document analysis if performed
}
```

**Kimi-Specific Notes**:

- Long-context support (200k tokens) enables full document analysis
- Large documents must be preserved correctly
- Document analysis results should be captured

**References**: Phase 5 (M-Export-Files-0 through M-Export-Files-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Kimi-Export-Canvas: Canvas/Artifacts

**Applicable**: ⚠️ Needs Investigation (Slides and Kimi Code modes may be artifact-like)

**Requirements** (if applicable):

- Detect Slides presentations as artifact-like content
- Detect Kimi Code containers as artifact-like content
- Extract artifacts content and metadata
- Store in `artifacts/{chatid}/` subdirectory
- Link artifacts to messages in JSON metadata

**Investigation Needed**:

- Does Slides mode create artifact-like presentations?
- Does Kimi Code mode create artifact-like code containers?
- Are they rendered separately from chat messages?
- Can they be downloaded/exported?

**References**: Phase 6 (M-Export-Canvas-0 through M-Export-Canvas-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Kimi-Export-Thoughts: K2 Thinking Reasoning

**Applicable**: ✅ Yes (K2 Thinking model supported)

**Requirements**:

- Extract K2 Thinking reasoning content
- Capture thinking metadata
- Map to email headers (X-Reasoning)
- Preserve thinking format (inline vs. collapsible)

**Export Format**:

Maildir X-headers:

```
X-Reasoning: <extracted thinking content>
X-Kimi-Model: K2 Thinking
X-Thinking-Style: unified-agent
```

**Kimi-Specific Notes**:

- K2 Thinking is "Thinking Agent" - decides when to reason vs. act
- More fluid tool integration than DeepSeek's strict separation
- Reasoning may appear inline or in separate section
- Must detect which model was used (K2 vs K2 Thinking)

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Kimi-Export-Research: Researcher Mode Workflows

**Applicable**: ⚠️ Needs Investigation (Researcher mode exists but process unclear)

**Requirements** (if multi-step research like Gemini):

- Extract research plan (if created)
- Capture intermediate research steps
- Preserve source citations
- Store final research report
- Map to email headers (X-Research-Plan, X-Sources)

**Investigation Needed**:

- Is Kimi Researcher mode multi-step like Gemini Deep Research?
- Does it create a research plan before executing?
- Are intermediate steps visible and exportable?
- What is the structure of the final report?

**Kimi-Specific Notes**:

- Long-context support (200k tokens) enables comprehensive research
- May leverage full web page analysis

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Kimi-Export-Search: Web Search & URL Analysis Sources

**Applicable**: ✅ Yes (Web Search toggle supported)

**Requirements**:

- Extract search source citations from responses
- Extract web page analysis citations
- Document citation format (needs investigation)
- Map to email headers (X-Sources, X-Search-Query, X-URL-Analyzed)
- Handle long-context web page analysis (up to 200k tokens)

**Export Format**:

Maildir X-headers:

```
X-Search-Enabled: true
X-Sources: [{"url": "...", "title": "...", "snippet": "..."}]
X-URL-Analyzed: https://example.com/long-document.html
X-Analysis-Token-Count: 45000
```

**Kimi-Specific Notes**:

- Long-context (200k tokens) enables analyzing entire web pages
- Web page analysis citations should be extracted as sources
- Citation format needs investigation
- May include token count for analyzed content

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Kimi-Export-Branches: Message Edit Branches

**Applicable**: ⚠️ Needs Investigation (Edit button observed but behavior unknown)

**Requirements** (if supported):

- Track message edit history
- Implement email threading model (Message-ID, In-Reply-To, References)
- Store each message version as separate .eml file
- Create index.json with conversation tree structure
- Support multi-level branching

**Investigation Needed**:

- Edit button was observed - what is the scope?
- Are branches created automatically on edit?
- Is there branch navigation UI?

**References**: Phase 8 (M-Export-Branches-0 through M-Export-Branches-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-Kimi-Export-Modes: Special Modes Metadata

**Applicable**: ✅ Yes (Slides, Kimi Code, OK Computer modes)

**Requirements**:

- Track which special mode was active for each message
- Capture mode-specific outputs (presentations, code containers)
- Store mode metadata in message headers
- Link mode outputs to messages

**Export Format**:

Maildir X-headers:

```
X-Kimi-Mode: Slides
X-Kimi-Output-Type: presentation
X-Kimi-Output-Path: artifacts/{chatid}/slides_20260125.pdf
```

**Kimi-Specific Notes**:

- Multiple specialized modes may affect conversation format
- Slides may produce downloadable presentations
- Kimi Code may create artifact-like containers
- OK Computer purpose unclear (needs investigation)

---

### M-Kimi-Export-LongContext: Long-Context Handling

**Applicable**: ✅ Yes (200k token context)

**Requirements**:

- Preserve long messages correctly (up to 200k tokens)
- Ensure UTF-8 encoding for Chinese characters
- Track context length metadata
- Handle truncation gracefully if needed

**Export Format**:

Maildir X-headers:

```
X-Kimi-Context-Length: 200000
X-Message-Token-Count: 45000
X-Language: zh-CN
```

**Kimi-Specific Notes**:

- **Critical**: Long messages (up to 200k tokens) must be preserved correctly
- **Critical**: Chinese characters must be preserved in UTF-8 encoding
- Context length is a key differentiator for Kimi
- May analyze entire documents/web pages inline

**References**: Kimi-specific requirement, not covered in standard phases

---

### M-Kimi-Export-Projects: Projects/Workspaces

**Applicable**: ❌ No (Kimi does not have native Projects support)

**Note**: Kimi does not have native Projects/workspace organization features as of Jan 2026. Only third-party Chrome extensions provide project-like organization. No implementation is planned until native support is added.

**References**: [AI-Chat-Services-Feature-Matrix.md](./AI-Chat-Services-Feature-Matrix.md) - Section 11

---

## Technical Notes

### Expected DOM Structure

_To be documented after investigation_

### Language Handling

Kimi supports both Chinese and English interfaces. Investigation needed to determine:

- How language preference is set
- Whether selectors differ between languages
- Whether to support both or default to one

### Known Capabilities

- Long-context support (up to 200k tokens)
- Document analysis (PDF, DOCX, TXT)
- Web page analysis via URL
- Multi-turn conversations with context retention

### Anti-Detection Requirements

Like other chat services, Kimi likely uses bot detection. Required flags:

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

- [Kimi Official Site (Chinese)](https://kimi.moonshot.cn)
- [Kimi Official Site (English)](https://kimi.ai)
- [Moonshot AI](https://www.moonshot.cn)
- [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)
