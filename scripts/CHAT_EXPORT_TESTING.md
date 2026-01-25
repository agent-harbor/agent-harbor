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
loadAndExtractMessages(page: Page, metadata: ChatMetadata): Promise<ChatMessage[]>;
```

### 2. Adapter Implementation

All four adapters now implement `loadAndExtractMessages()` with scrolling:

- **ChatGPTAdapter** (`extractors/chatgpt-adapter.ts`)
- **ClaudeAdapter** (`extractors/claude-adapter.ts`)
- **GeminiAdapter** (`extractors/gemini-adapter.ts`)
- **GrokAdapter** (`extractors/grok-adapter.ts`)

Each adapter:

1. Waits for initial page hydration (2000ms)
2. Scrolls to top to load oldest messages (up to 30 iterations)
3. Scrolls to bottom to ensure all messages loaded (up to 50 iterations)
4. Resets scroll to top for consistent view
5. Extracts all messages using service-specific DOM patterns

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

- Navigation failures → timeout after 60s
- Missing DOM elements → return empty arrays
- Scroll failures → continue extraction with loaded messages
- Invalid message structure → filter out malformed messages

## Future Enhancements

### Potential Improvements

1. **Parallel Scrolling**: Scroll detection could be optimized by monitoring element counts instead of just scrollHeight
2. **Service-specific tuning**: Each service could have different scroll timing parameters
3. **Resume capability**: Track scroll position to resume interrupted downloads
4. **Message deduplication**: Detect and skip already-downloaded messages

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
