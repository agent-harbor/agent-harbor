# Kimi Chat Adapter Status

## Service Information

- **Service**: Kimi Chat (月之暗面)
- **Domain**: kimi.moonshot.cn (Chinese) / kimi.ai (English)
- **Type**: Chat Service (research workflows)
- **Provider**: Moonshot AI (月之暗面)
- **Authentication**: Phone/WeChat/Email
- **Last Updated**: 2026-01-25

## Current Status

🚧 **PENDING** - Awaiting user login and DOM investigation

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

### M-Kimi-7: Feature Capabilities (🚧 PENDING)

**Goal**: Discover and enable service-specific features.

**Features to investigate**:

- Web search integration
- File/document upload (PDF, DOCX, etc.)
- URL analysis
- Multi-modal capabilities (if any)

**Test**: `test_kimi_features`

**Acceptance**:

- [ ] Feature discovery implemented
- [ ] Feature activation tested
- [ ] Capabilities documented

---

### M-Kimi-8: Chat Export (🚧 PENDING)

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

**Advanced Export Features** (see [Cloud-Automation.status.md](../../../../../specs/Public/Cloud-Automation.status.md) Phases 4-8):

After basic chat export is working, implement these advanced features:

1. **Incremental Updates** (M-Export-Incr): Track messageCount/lastSyncedAt, detect new messages and chats
2. **File Attachments** (M-Export-Files): Download PDFs, DOCX, images, etc. (Kimi supports document upload)
3. **Canvas/Artifacts** (M-Export-Canvas): Not applicable (Kimi does not have this feature)
4. **Thoughts/Sources** (M-Export-Thoughts): Extract agent reasoning if available, web search sources, map to X-headers
5. **Message Branches** (M-Export-Branches): Track message edit history using email threading model

**Kimi-Specific Notes**:

- Long-context messages (up to 200k tokens) must be preserved correctly
- Chinese characters must be preserved in UTF-8 encoding
- Web page analysis citations should be extracted as sources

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
- [Cloud-Automation.status.md](../../../../../specs/Public/Cloud-Automation.status.md)
