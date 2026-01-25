# chat.z.ai Adapter Status

## Service Information

- **Service**: chat.z.ai
- **Domain**: chat.z.ai
- **Type**: Chat Service (research workflows)
- **Provider**: Z.AI (company TBD)
- **Authentication**: Email/OAuth (TBD)
- **Last Updated**: 2026-01-25

## Current Status

🚧 **PENDING** - Awaiting user login and service investigation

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

### M-ChatZAI-7: Feature Capabilities (🚧 PENDING)

**Goal**: Discover and enable service-specific features.

**Features to investigate**:

- Web search integration
- Code execution
- File uploads
- Multi-modal capabilities
- Any unique features

**Test**: `test_chatzai_features`

**Acceptance**:

- [ ] Feature discovery implemented
- [ ] Feature activation tested
- [ ] Capabilities documented

---

### M-ChatZAI-8: Chat Export (🚧 PENDING)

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

**Advanced Export Features** (see [Cloud-Automation.status.md](../../../../../specs/Public/Cloud-Automation.status.md) Phases 4-8):

After basic chat export is working, implement these advanced features:

1. **Incremental Updates** (M-Export-Incr): Track messageCount/lastSyncedAt, detect new messages and chats
2. **File Attachments** (M-Export-Files): Download and archive files (investigate if supported)
3. **Canvas/Artifacts** (M-Export-Canvas): Investigate if chat.z.ai has similar features
4. **Thoughts/Sources** (M-Export-Thoughts): Extract reasoning/thinking if available, map to X-headers
5. **Message Branches** (M-Export-Branches): Track message edit history using email threading model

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
- [Cloud-Automation.status.md](../../../../../specs/Public/Cloud-Automation.status.md)
