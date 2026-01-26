# Kimi Chat Export Adapter

## Overview

The Kimi adapter implements chat discovery and message extraction for [Kimi](https://kimi.moonshot.cn), an AI assistant developed by Moonshot AI. This adapter follows the standard IChatServiceAdapter interface and supports exporting chat conversations with full message history, attachments, and metadata.

## Service Information

- **Name**: Kimi
- **URL**: <https://kimi.moonshot.cn>
- **Developer**: Moonshot AI
- **Region**: Primarily serves Chinese-language users

## Features

### Implemented Features

1. **Chat Discovery**
   - List all chats from sidebar navigation
   - Extract chat IDs and titles
   - Handle collapsed/expandable sidebar menus

2. **Message Extraction**
   - Multi-strategy DOM extraction:
     - Data attributes (data-role, data-message-author-role)
     - Custom elements and CSS classes
     - Button proximity detection (Edit/Copy buttons)
   - Full conversation history with user/assistant roles
   - Bidirectional scrolling for lazy-loaded messages

3. **Attachment Support**
   - Image extraction from message content
   - File download links
   - Document attachments (Kimi supports document analysis)
   - Document preview elements

4. **Canvas/Artifact Extraction**
   - Code block extraction (>100 characters)
   - Language detection from CSS classes
   - Embedded document containers

5. **Metadata Extraction**
   - AI reasoning/thinking process (if exposed in UI)
   - Web sources and citations
   - Search queries
   - Tool invocations
   - Inline citation parsing

6. **Edit Detection (Stub)**
   - Framework for detecting edited messages
   - Version tracking infrastructure
   - Requires UI analysis for full implementation

### Extraction Strategies

The adapter uses multiple fallback strategies to handle various UI implementations:

1. **Primary Strategy**: Data attributes
   - Looks for `data-role` or `data-message-author-role` attributes
   - Most reliable method used by modern chat UIs

2. **Secondary Strategy**: Class-based detection
   - Searches for CSS classes containing "user-message", "assistant-message", "kimi-message"
   - Handles custom component implementations

3. **Tertiary Strategy**: Button proximity
   - Locates Edit buttons for user messages
   - Locates Copy/Like buttons for assistant messages
   - Traverses DOM tree to find message content

## Configuration

### Service Config

```typescript
{
  name: 'Kimi',
  url: 'https://kimi.moonshot.cn',
  chatLinkSelector: 'a[href^="/chat/"]',
  chatUrlPattern: /\/chat\/([a-zA-Z0-9-_]+)/,
  messageContainerSelector: '[data-role], [data-message-author-role]',
  userMessageIndicator: '[data-role="user"], [data-message-author-role="user"]',
  assistantMessageIndicator: '[data-role="assistant"], [data-message-author-role="assistant"]',
  titleSelector: 'h1, header [class*="title"], [data-testid="conversation-title"]'
}
```

### Selectors (To Be Verified)

**Note**: These selectors are based on common patterns and need verification through manual UI inspection.

- **Chat Links**: `a[href^="/chat/"]`
- **Message Containers**: `[data-role], [data-message-author-role]`
- **User Messages**: `[data-role="user"], [data-message-author-role="user"]`
- **Assistant Messages**: `[data-role="assistant"], [data-message-author-role="assistant"]`
- **Title**: `h1, header [class*="title"], [data-testid="conversation-title"]`

## Usage

### Test Interface Implementation

```bash
npx ts-node scripts/test-kimi-adapter.ts
```

### Discover Chats

```bash
npx ts-node scripts/chat-sync.ts discover kimi
```

### Download Chats

```bash
npx ts-node scripts/chat-sync.ts download kimi
```

### Full Sync (Discover + Download)

```bash
npx ts-node scripts/chat-sync.ts sync kimi
```

### Incremental Sync

```bash
npx ts-node scripts/chat-sync.ts sync kimi --incremental
```

### Parallel Download

```bash
npx ts-node scripts/chat-sync.ts sync kimi --workers 3
```

## Export Format

### Maildir Structure

```
chat-exports/
└── kimi/
    ├── new/          # Discovered chats (queued for download)
    ├── tmp/          # Chats being downloaded
    └── cur/          # Completed chat exports
        ├── 1234567890.abc123_xyz.kimi
        └── attachments/
            └── abc123_xyz/
                ├── image.png
                └── document.pdf
```

### Chat Export JSON

```json
{
  "metadata": {
    "chatId": "abc123-xyz",
    "url": "https://kimi.moonshot.cn/chat/abc123-xyz",
    "title": "Chat Title",
    "service": "Kimi",
    "discoveredAt": "2026-01-26T00:00:00.000Z",
    "lastSyncedAt": "2026-01-26T00:00:00.000Z",
    "messageCount": 10
  },
  "messages": [
    {
      "role": "user",
      "content": "User message text",
      "timestamp": "2026-01-26T00:00:00.000Z",
      "attachments": [
        {
          "filename": "document.pdf",
          "path": "attachments/abc123-xyz/document.pdf",
          "type": "application/pdf",
          "size": 12345,
          "url": "https://kimi.moonshot.cn/file/..."
        }
      ]
    },
    {
      "role": "assistant",
      "content": "Assistant response text",
      "timestamp": "2026-01-26T00:01:00.000Z",
      "metadata": {
        "thinking": "Reasoning process...",
        "sources": [
          {
            "url": "https://example.com",
            "title": "Source Title",
            "snippet": "Relevant excerpt..."
          }
        ]
      }
    }
  ]
}
```

## Limitations

### Known Limitations

1. **Selector Verification Required**
   - Selectors are based on common patterns
   - Need manual verification with actual Kimi UI
   - May require updates after UI changes

2. **Edit Detection Incomplete**
   - Stub implementation provided
   - Full edit history tracking requires UI analysis
   - Message branching not yet supported

3. **Metadata Extraction**
   - Depends on UI exposing thinking/reasoning
   - Source extraction requires search features
   - May vary based on Kimi's feature set

4. **Authentication**
   - Requires manual login to Kimi
   - Uses persistent browser profile
   - No automated authentication

5. **Language Support**
   - Primarily tested with Chinese UI
   - May need adjustments for other language interfaces

### Rate Limiting

- Kimi may implement rate limiting
- Use `--workers 1` for conservative download speed
- Increase workers cautiously to avoid triggering limits

## Development Notes

### Verification Workflow

1. **Manual Login**

   ```bash
   # Login to Kimi using browser profile
   chromium --user-data-dir=~/.local/share/agent-browser-profiles/default/browsers/chromium
   ```

2. **Inspect UI**
   - Open browser DevTools (F12)
   - Navigate to chat page
   - Inspect message elements
   - Verify selectors in adapter code

3. **Update Selectors**
   - Modify `scripts/extractors/kimi-adapter.ts`
   - Update `config` object with correct selectors
   - Test with `npx ts-node scripts/test-kimi-adapter.ts`

4. **Test Export**
   ```bash
   # Test single chat export
   npx ts-node scripts/chat-sync.ts sync kimi
   ```

### Debugging

Enable verbose logging by checking browser console:

```bash
# Run with visible browser
# (Requires modifying launchBrowser to set headless: false)
npx ts-node scripts/chat-sync.ts discover kimi
```

### Common Issues

1. **No chats found**
   - Check if sidebar needs to be expanded
   - Verify `chatLinkSelector` matches actual links
   - Ensure user is logged in

2. **Messages not extracted**
   - Verify `messageContainerSelector` matches message elements
   - Check if messages use different attributes
   - Inspect DOM structure with DevTools

3. **Incomplete message history**
   - Increase scroll timeout in `scrollChatToLoadAllMessages`
   - Check for alternative scrolling mechanisms
   - Verify lazy loading detection

## Future Enhancements

### Planned Features

1. **Enhanced Edit Detection**
   - Full edit history tracking
   - Message branching support
   - Version management

2. **Quick Metadata Fetching**
   - Implement `getQuickMetadata()` for incremental sync
   - Extract message count without full download
   - Faster change detection

3. **Advanced Attachment Handling**
   - Support for Kimi-specific document formats
   - Document analysis results extraction
   - Large file handling

4. **Better Error Handling**
   - Retry logic for transient failures
   - Graceful degradation for missing features
   - Detailed error reporting

5. **Performance Optimization**
   - Parallel message extraction
   - Efficient scrolling algorithms
   - Caching for repeated exports

## References

- [Kimi Official Website](https://kimi.moonshot.cn)
- [Moonshot AI](https://www.moonshot.cn)
- [Chat Export Architecture](../docs/CHAT_EXPORT_ARCHITECTURE.md)
- [Maildir Specification](../docs/MAILDIR_ARCHITECTURE.md)

## Contributing

When contributing improvements to the Kimi adapter:

1. Test with real Kimi account and conversations
2. Verify selectors work across different UI states
3. Update documentation with findings
4. Add comprehensive error handling
5. Follow existing adapter patterns
6. Include inline documentation for UI-specific quirks

## License

Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
