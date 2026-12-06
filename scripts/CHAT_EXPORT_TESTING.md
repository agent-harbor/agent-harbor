# Chat Export Integration Testing

This document describes the testing strategy for M-Export-Mail-4: Integration with message extractors.

## Overview

The chat export system follows the Maildir architecture with three key phases:

1. **Discovery**: Find all chats and add metadata to `new/`
2. **Download**: Process chats from `new/` → `tmp/` → `cur/` with message extraction
3. **Extraction**: Load all messages with proper scrolling support

## Changes Made

### 1. Interface Enhancement (`chat-export-interfaces.ts`)

Added `loadAndExtractMessages()` method to `IChatServiceAdapter`:

```typescript
/**
 * Load chat and extract all messages with proper scrolling support
 * This is the primary method for complete chat download
 */
loadAndExtractMessages(page: Page, metadata: ChatMetadata): Promise<ExtractionResult>;

interface ExtractionResult {
  messages: ChatMessage[];
  /** complete: the whole history is in `messages`; partial: some of it;
   *  failed: the page could not be read */
  completeness: 'complete' | 'partial' | 'failed';
  /** why the result is not complete (which bound was not reached) */
  reason?: string;
}
```

An extraction is `complete` only on evidence: the traversal reached the start
of the conversation (the service's first-message position, with no "load
older" control left) and its end (the composer follows the last turn), and a
final pass added no message. Running out of iterations, a scroll that fails,
or a page with no message elements is not that evidence.

### 2. Adapter Implementation

Each of the four adapters implements `loadAndExtractMessages()` with scrolling:

- **ChatGPTAdapter** (`extractors/chatgpt-adapter.ts`)
- **ClaudeAdapter** (`extractors/claude-adapter.ts`)
- **GeminiAdapter** (`extractors/gemini-adapter.ts`)
- **GrokAdapter** (`extractors/grok-adapter.ts`)

Each adapter:

1. Waits for initial page hydration (2000ms)
2. Scrolls to top to load oldest messages (up to 30 iterations)
3. Scrolls to bottom to ensure all messages loaded (up to 50 iterations)
4. Extracts the messages in view after every scroll step, not once at the end,
   and merges them by stable message identity, so a virtualized list that
   keeps only the visible turns in the DOM still yields every turn. The
   identity is the service's message ID, or where it has none the turn index
   the service renders on each turn (for example ChatGPT's
   `data-testid="conversation-turn-N"`). It is never an element's index among
   the turns currently rendered, which shifts as turns mount and unmount, and
   never the content hash alone: two identical prompts are two turns. The
   content hash is stored with each turn and a turn whose identity is seen
   again with a different hash is a conflict, reported as `partial`. A
   service whose page shows neither an ID nor a turn index is merged only
   when one scroll step saw every turn; otherwise its extraction is `partial`
5. Returns the merged messages with their completeness

### 3. Chat Sync Integration (`chat-sync.ts`)

Updated `downloadChat()` function to use the new method:

```typescript
// Old approach - no scrolling, may miss messages
return await adapter.extractMessages(page, metadata);

// New approach - with scrolling support
return await adapter.loadAndExtractMessages(page, metadata);
```

### 4. Backwards Compatibility

The old `extractMessages()` method is retained for:

- Backwards compatibility
- Scenarios where scrolling isn't needed
- Testing/debugging specific extraction logic

## Testing

### Integration Test Suite

Run the integration tests with:

```bash
# With specific test URLs
TEST_CHAT_URL_CHATGPT="https://chatgpt.com/c/..." \
TEST_CHAT_URL_CLAUDE="https://claude.ai/chat/..." \
TEST_CHAT_URL_GEMINI="https://gemini.google.com/app/..." \
TEST_CHAT_URL_GROK="https://grok.com/c/..." \
npx ts-node scripts/test-chat-sync-integration.ts

# Skip live tests (for CI)
SKIP_LIVE_TESTS=1 npx ts-node scripts/test-chat-sync-integration.ts
```

### Test Coverage

The test suite (`test-chat-sync-integration.ts`) validates:

1. **ChatGPT Adapter Scrolling**
   - Navigates to chat URL
   - Calls `loadAndExtractMessages()`
   - Verifies messages extracted
   - Validates message structure (role, content)

2. **Claude Adapter Scrolling**
   - Same as ChatGPT
   - Tests ProseMirror DOM structure

3. **Gemini Adapter Scrolling**
   - Same as ChatGPT
   - Tests custom elements (user-query, model-response)

4. **Grok Adapter Scrolling**
   - Same as ChatGPT
   - Tests button proximity detection

5. **Backwards Compatibility**
   - Ensures old `extractMessages()` still works
   - Validates interface compatibility

### Manual Testing

Test the full Maildir workflow:

```bash
# 1. Discover chats
npx ts-node scripts/chat-sync.ts discover claude

# 2. Download chats (uses new scrolling logic)
npx ts-node scripts/chat-sync.ts download claude

# 3. Verify downloaded chats
npx ts-node scripts/chat-sync.ts stats claude

# 4. Inspect a downloaded chat
cat chat-exports/claude/cur/<filename>.json | jq '.messages | length'
```

## Implementation Details

### Scrolling Algorithm

The scrolling logic is implemented as a private method in each adapter:

```typescript
private async scrollChatToLoadAllMessages(page: Page): Promise<void> {
  // Phase 1: Scroll up to load oldest messages
  // - Uses main element or body as scroll container
  // - Scrolls to top (scrollTop = 0)
  // - Monitors scrollHeight for stability
  // - Stops after 3 stable iterations or 30 max iterations

  // Phase 2: Scroll down to load newest messages
  // - Scrolls to bottom (scrollTop = scrollHeight)
  // - Monitors scrollHeight for stability
  // - Stops after 3 stable iterations or 50 max iterations

  // Phase 3: Reset to top
  // - Scrolls back to top for consistent state
  // - Brief wait for final settling
}
```

### Timing Considerations

- **Initial hydration**: 2000ms (consistent across services)
- **Scroll delays**: 1000ms between scroll iterations
- **Stability threshold**: 3 consecutive iterations with no height change
- **Max iterations**: 30 for upward, 50 for downward scrolling

These values were chosen based on empirical testing with real chat histories.

### Error Handling

All adapter methods handle errors gracefully:

- Navigation failures → timeout after 60s, result `failed`
- Missing DOM elements → result `failed`, never an empty `complete` result
- Scroll failures or an exhausted iteration bound → result `partial` with the
  messages merged so far and the bound that was not reached
- Invalid message structure → filter out malformed messages, result `partial`

Only a `complete` result moves a chat from `tmp/` to `cur/` or replaces an
existing export. A `partial` result is stored with `incompleteArtifacts:
[{"kind": "history"}]` (see `docs/Incremental-Sync-Guide.md`) only when the
chat has no export yet, and never replaces one; a `failed` result fails the
download. Either way the next sync retries the chat.

## Future Enhancements

### Potential Improvements

1. **Parallel Scrolling**: Scroll detection could be optimized by monitoring element counts instead of just scrollHeight
2. **Service-specific tuning**: Each service could have different scroll timing parameters
3. **Resume capability**: Track scroll position to resume interrupted downloads

### Additional Test Coverage

Consider adding:

- Performance benchmarks for large chats (>1000 messages)
- Reliability tests for flaky network conditions
- Validation against known chat exports
- Cross-service comparison tests

## References

- **Maildir Spec**: See `scripts/chat-export-interfaces.ts` for interface documentation
- **Download Script**: See `scripts/download-chats.ts` for original scrolling implementation
- **Status File**: See milestone M-Export-Mail-4 in project status files
- **Browser Automation**: See `docs/Browser-Automation-Development-Guide.md`
