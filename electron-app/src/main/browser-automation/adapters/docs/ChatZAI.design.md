# chat.z.ai Adapter Design

## Service Information

- **Service**: chat.z.ai
- **Domain**: chat.z.ai
- **Type**: Chat Service (research workflows)
- **Provider**: Z.AI (company TBD)
- **Authentication**: Email/OAuth (TBD)
- **Last Updated**: 2026-01-25

## Historical scope

> Archived design from 2026-01-25. The [migration inventory](../../../../../../docs/archive/milestone-status/adapters.md#chatzai) links to the active plan. All observations, prerequisites and checklists below describe the original proposal.

## Overview

chat.z.ai is an AI chat service. Service details, capabilities, and provider information to be documented after initial investigation.

## Prerequisites

- [ ] M0.L: Manual login completed for chat.z.ai
- [ ] M0.V: Login verification passing
- [ ] DOM structure investigation completed
- [ ] Service capabilities documented

## Implementation Milestones

### M-ChatZAI-0: Login Verification (🚧 PENDING)

**Goal**: Verify that authentication persists across sessions.

**Selectors to discover**:

- Logged-in indicator (e.g., user avatar, email, settings menu)
- Main navigation elements
- Account/profile access

**Test**: `test_chatzai_login_verification`

**Acceptance**:

- [ ] Selector identified for logged-in state
- [ ] Automated verification script works
- [ ] Login persists across browser restarts

---

### M-ChatZAI-1: Chat History Listing (🚧 PENDING)

**Goal**: Extract list of existing chats from sidebar or menu.

**Selectors to discover**:

- Chat list container (sidebar, menu, dialog)
- Chat link pattern (href format)
- Chat title elements
- Infinite scroll triggers (if any)

**Test**: `test_chatzai_list_chats`

**Acceptance**:

- [ ] Chat links extracted successfully
- [ ] Chat IDs parsed from URLs
- [ ] Infinite scroll handled (if applicable)
- [ ] Returns `Vec<ChatMetadata>`

---

### M-ChatZAI-2: Load Chat Messages (🚧 PENDING)

**Goal**: Navigate to a chat and extract message history.

**Selectors to discover**:

- User message containers
- Assistant message containers
- Message content elements
- Timestamp elements (if available)

**Test**: `test_chatzai_load_chat_messages`

**Acceptance**:

- [ ] Messages extracted in correct order
- [ ] User/assistant roles correctly identified
- [ ] Markdown formatting preserved
- [ ] Returns `Vec<ChatMessage>`

---

### M-ChatZAI-3: New Chat Creation (🚧 PENDING)

**Goal**: Create a new chat session.

**Selectors to discover**:

- New chat button/link
- Chat input field
- Initial page load indicators

**Test**: `test_chatzai_new_chat`

**Acceptance**:

- [ ] New chat created successfully
- [ ] Input field ready for prompt
- [ ] Chat URL/ID obtained

---

### M-ChatZAI-4: Prompt Submission (🚧 PENDING)

**Goal**: Submit a prompt and receive non-streamed response.

**Selectors to discover**:

- Input textarea
- Submit button
- Stop button (for streaming detection)
- Response completion indicator

**Test**: `test_chatzai_submit_prompt`

**Acceptance**:

- [ ] Prompt submitted successfully
- [ ] Response received
- [ ] Full response text extracted

---

### M-ChatZAI-5: Streaming Observation (🚧 PENDING)

**Goal**: Observe streaming response in real-time.

**Selectors to discover**:

- Response container for MutationObserver
- Streaming indicators
- Completion indicators

**Test**: `test_chatzai_streaming`

**Acceptance**:

- [ ] Stream events captured
- [ ] Incremental text deltas observed
- [ ] Completion detected
- [ ] Returns `AsyncGenerator<ChatStreamEvent>`

---

### M-ChatZAI-6: Model Selection (🚧 PENDING)

**Goal**: Switch between available models (if applicable).

**Selectors to discover**:

- Model selector dropdown/menu
- Available model options
- Current model indicator

**Test**: `test_chatzai_model_selection`

**Acceptance**:

- [ ] Model list retrieved (if applicable)
- [ ] Model switched successfully (if applicable)
- [ ] Current model verified

---

### M-ChatZAI-7: Deep Think Mode (🚧 PENDING)

**Goal**: Enable Deep Think mode and extract reasoning content.

**Selectors to discover**:

- Deep Think toggle (toggle before send)
- "Thought Process" button
- Thinking section container
- Thinking content element

**Test**: `test_chatzai_deep_think`

**Acceptance**:

- [ ] Deep Think toggle identified and functional
- [ ] "Thought Process" button detected
- [ ] Thinking section expanded successfully
- [ ] Thinking content extracted
- [ ] Expanded/collapsed states handled

**ChatZAI-Specific Notes**:

- "Thought Process" button expands reasoning section
- Must detect expanded/collapsed state
- May be similar to DeepSeek's collapsible thinking

---

### M-ChatZAI-8: Deep Research Mode (🚧 PENDING)

**Goal**: Test Deep Research mode to determine if it's multi-step like Gemini.

**Selectors to discover**:

- Deep Research mode selector/toggle
- Research plan container (if multi-step)
- Research progress indicators
- Source citation elements
- Final report structure

**Test**: `test_chatzai_deep_research`

**Acceptance**:

- [ ] Deep Research mode activated
- [ ] Process documented (multi-step vs. enhanced prompting)
- [ ] Output format captured
- [ ] Source citations extracted (if applicable)
- [ ] Research plan preserved (if multi-step)

**Investigation Needed**:

- Is ChatZAI Deep Research multi-step like Gemini Deep Research?
- Does it create a research plan before executing?
- Are intermediate steps visible?
- What is the final output format?

---

### M-ChatZAI-9: Web Search Integration (🚧 PENDING)

**Goal**: Enable web search (Single/Advanced modes) and extract source citations.

**Selectors to discover**:

- Search toggle (Single/Advanced modes)
- Mode selector (Single vs. Advanced)
- Source citation elements
- Citation format/structure

**Test**: `test_chatzai_web_search`

**Acceptance**:

- [ ] Search toggle identified
- [ ] Single mode tested and documented
- [ ] Advanced mode tested and documented
- [ ] Citation format documented
- [ ] Source metadata extracted

**ChatZAI-Specific Notes**:

- Two search modes: Single search, Advanced search
- Citation format needs investigation
- Difference between Single and Advanced modes unclear

---

### M-ChatZAI-10: File Upload (🚧 PENDING)

**Goal**: Upload files and detect file references in messages.

**Selectors to discover**:

- Upload button/area
- File attachment indicators
- File reference elements in messages
- Download buttons for AI-generated files

**Test**: `test_chatzai_file_upload`

**Acceptance**:

- [ ] Upload button identified
- [ ] File upload successful (within 10 file, 50 MB per file limits)
- [ ] File references detected in user messages
- [ ] AI-generated files detected in responses
- [ ] File metadata extracted

**ChatZAI-Specific Notes**:

- **Documented limits**: 10 files max, 50 MB per file (only service with documented limits)
- Limits must be enforced during upload testing

---

### M-ChatZAI-11: Special Modes (🚧 PENDING)

**Goal**: Test special modes (AI Slides, Full-Stack, Magic Design, Write Code) to determine output structure.

**Modes to investigate**:

- **AI Slides**: Generate presentations (potentially artifact-like?)
- **Full-Stack**: Full-stack development mode
- **Magic Design**: Design mode
- **Write Code**: Code generation mode

**Selectors to discover**:

- Mode selector/switcher
- Mode-specific UI elements
- Output containers (artifacts, slides, etc.)
- Download/export buttons

**Test**: `test_chatzai_special_modes`

**Acceptance**:

- [ ] All modes activated successfully
- [ ] Output format documented for each mode
- [ ] Artifact-like features identified (if any)
- [ ] Mode-specific metadata captured

**Investigation Needed**:

- Do these modes affect message structure?
- Does AI Slides create artifact-like presentations?
- Are outputs downloadable?
- What file formats are produced?

---

### M-ChatZAI-12: Message Editing & Branching (🚧 PENDING)

**Goal**: Test message editing behavior and branch creation.

**Selectors to discover**:

- Edit button for messages
- Edit scope (which messages can be edited)
- Branch navigation buttons (prev/next)
- Branch indicators

**Test**: `test_chatzai_message_editing`

**Acceptance**:

- [ ] Edit button functionality documented
- [ ] Edit scope determined (last message only vs. any message)
- [ ] Branch creation confirmed
- [ ] Branch navigation tested
- [ ] Branching behavior documented

**Investigation Needed**:

- Does ChatZAI support editing all messages or only the last one?
- Are branches created automatically on edit?
- Is there branch navigation UI?

---

### M-ChatZAI-13: Chat Export (🚧 PENDING)

**Goal**: Add chat.z.ai support to Maildir-based chat export system.

**Architecture**: Uses Maildir format (new/, tmp/, cur/) for reliable state management.

**Requirements**:

- [ ] Implement `IChatServiceAdapter` for ChatZAI
  - `listChats(page)` - Discover all chats
  - `extractMessages(page, metadata)` - Extract messages from chat
- [ ] Add ServiceConfig entry with discovered selectors
- [ ] Document extraction pattern (custom elements, button proximity, data attributes, etc.)
- [ ] Handle infinite scroll (if applicable)
- [ ] Handle special UI (command menu, dialogs, etc.)

**Test**:

```bash
# Discovery phase
npx ts-node scripts/chat-sync.ts discover chatzai

# Download phase
npx ts-node scripts/chat-sync.ts download chatzai

# Or combined
npx ts-node scripts/chat-sync.ts sync chatzai --limit 3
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

### M-ChatZAI-Export-Incr: Incremental Updates

**Applicable**: ✅ Yes

**Requirements**:

- Track `messageCount` and `lastSyncedAt` in Maildir metadata
- Detect new messages in existing conversations
- Detect new conversation threads
- Support `--incremental` flag in chat-sync.ts

**References**: Phase 4 (M-Export-Incr-0 through M-Export-Incr-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-ChatZAI-Export-Files: File Attachments

**Applicable**: ✅ Yes (FileUpload feature supported with documented limits)

**Requirements**:

- Download images, PDFs, documents from conversation messages
- Store in `attachments/{chatid}/` subdirectory
- Include attachment metadata (filename, path, type, size, URL) in JSON
- Handle inline images and document references
- Enforce documented limits (10 files, 50 MB per file)

**Export Format**:

```typescript
interface ChatZAIAttachment {
  filename: string;
  path: string; // relative path in attachments/
  mimeType: string;
  size: number; // must be ≤ 50 MB
  uploadedAt?: string;
  isUserUpload: boolean;
}
```

**ChatZAI-Specific Notes**:

- **Only service with documented limits**: 10 files max, 50 MB per file
- These limits should be reflected in export validation

**References**: Phase 5 (M-Export-Files-0 through M-Export-Files-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-ChatZAI-Export-Canvas: Canvas/Artifacts

**Applicable**: ⚠️ Needs Investigation (AI Slides may be artifact-like)

**Requirements** (if applicable):

- Detect AI Slides presentations as artifact-like content
- Extract slides content and metadata
- Store in `artifacts/{chatid}/` subdirectory
- Link artifacts to messages in JSON metadata

**Investigation Needed**:

- Does AI Slides mode create artifact-like presentations?
- Are slides rendered separately from chat messages?
- Can slides be downloaded/exported?
- What file formats are used (PDF, PPTX, HTML)?

**References**: Phase 6 (M-Export-Canvas-0 through M-Export-Canvas-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-ChatZAI-Export-Thoughts: Deep Think Reasoning

**Applicable**: ✅ Yes (Deep Think feature supported)

**Requirements**:

- Extract Deep Think reasoning content via "Thought Process" button
- Capture thinking metadata
- Map to email headers (X-Reasoning)
- Preserve expanded/collapsed state

**Export Format**:

Maildir X-headers:

```
X-Reasoning: <extracted thinking content>
X-Thought-Process-Collapsed: false
```

**ChatZAI-Specific Notes**:

- "Thought Process" button expands reasoning section
- Must detect expanded/collapsed state in UI
- Similar to DeepSeek's collapsible thinking

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-ChatZAI-Export-Research: Deep Research Workflows

**Applicable**: ⚠️ Needs Investigation (Deep Research mode exists but process unclear)

**Requirements** (if multi-step research like Gemini):

- Extract research plan (if created)
- Capture intermediate research steps
- Preserve source citations
- Store final research report
- Map to email headers (X-Research-Plan, X-Sources)

**Investigation Needed**:

- Is ChatZAI Deep Research multi-step like Gemini?
- Does it create a research plan before executing?
- Are intermediate steps visible and exportable?
- What is the structure of the final report?

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-ChatZAI-Export-Search: Web Search Sources

**Applicable**: ✅ Yes (Web Search with Single/Advanced modes)

**Requirements**:

- Extract search source citations from responses
- Document citation format (needs investigation)
- Map to email headers (X-Sources, X-Search-Query, X-Search-Mode)
- Track search mode used (Single vs. Advanced)

**Export Format**:

Maildir X-headers:

```
X-Search-Enabled: true
X-Search-Mode: Advanced
X-Sources: [{"url": "...", "title": "...", "snippet": "..."}]
```

**ChatZAI-Specific Notes**:

- Two search modes: Single and Advanced
- Mode used should be tracked in metadata
- Citation format needs investigation

**References**: Phase 7 (M-Export-Thoughts-0 through M-Export-Thoughts-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-ChatZAI-Export-Branches: Message Edit Branches

**Applicable**: ⚠️ Needs Investigation (message editing behavior unknown)

**Requirements** (if supported):

- Track message edit history
- Implement email threading model (Message-ID, In-Reply-To, References)
- Store each message version as separate .eml file
- Create index.json with conversation tree structure
- Support multi-level branching

**Investigation Needed**:

- Does ChatZAI support message editing?
- What is the scope (last message only vs. any message)?
- Are branches created automatically on edit?
- Is there branch navigation UI?

**References**: Phase 8 (M-Export-Branches-0 through M-Export-Branches-3) in [Cloud Automation](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)

---

### M-ChatZAI-Export-Modes: Special Modes Metadata

**Applicable**: ✅ Yes (AI Slides, Full-Stack, Magic Design, Write Code modes)

**Requirements**:

- Track which special mode was active for each message
- Capture mode-specific outputs (presentations, designs, code)
- Store mode metadata in message headers
- Link mode outputs to messages

**Export Format**:

Maildir X-headers:

```
X-ChatZAI-Mode: AI Slides
X-ChatZAI-Output-Type: presentation
X-ChatZAI-Output-Path: artifacts/{chatid}/slides_20260125.pdf
```

**ChatZAI-Specific Notes**:

- Multiple specialized modes affect conversation format
- AI Slides may produce downloadable presentations
- Each mode may have different output structures

---

### M-ChatZAI-Export-Projects: Projects/Workspaces

**Applicable**: ❌ No (chat.z.ai does not have native Projects support)

**Note**: chat.z.ai does not have native Projects/workspace organization features as of Jan 2026. Only third-party Chrome extensions provide project-like organization. No implementation is planned until native support is confirmed and released.

**References**: [AI-Chat-Services-Feature-Matrix.md](./AI-Chat-Services-Feature-Matrix.md) - Section 11

---

## Technical Notes

### Expected DOM Structure

_To be documented after investigation_

### Service Capabilities

_To be documented after investigation_

### Known Limitations

_To be documented after investigation_

### Anti-Detection Requirements

Like other chat services, chat.z.ai likely uses bot detection. Required flags:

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

- [chat.z.ai Official Site](https://chat.z.ai)
- [archived cloud automation record](../../../../../../docs/archive/milestone-status/Cloud-Automation.md)
