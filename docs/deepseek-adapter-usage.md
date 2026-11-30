# DeepSeek Adapter Usage Guide

## Quick Start

### Prerequisites

1. **DeepSeek Account**: Create an account at <https://chat.deepseek.com>
2. **Browser Profile**: Set up authenticated browser profile
3. **Node.js**: Ensure Node.js is installed (comes with Nix dev shell)

### Basic Commands

```bash
# Discover all chats and queue for download
npx ts-node scripts/chat-sync.ts discover deepseek

# Download queued chats
npx ts-node scripts/chat-sync.ts download deepseek

# Discover and download in one command
npx ts-node scripts/chat-sync.ts sync deepseek

# View statistics
npx ts-node scripts/chat-sync.ts stats deepseek
```

## Advanced Usage

### Incremental Sync

Only discover new or modified chats:

```bash
npx ts-node scripts/chat-sync.ts discover deepseek --incremental
npx ts-node scripts/chat-sync.ts sync deepseek --incremental
```

### Parallel Downloads

Download multiple chats simultaneously:

```bash
# Use 3 worker threads
npx ts-node scripts/chat-sync.ts download deepseek --workers 3

# Combined with sync
npx ts-node scripts/chat-sync.ts sync deepseek --incremental --workers 2
```

### Resume Interrupted Downloads

If downloads were interrupted (crash, network issue, etc.):

```bash
npx ts-node scripts/chat-sync.ts resume deepseek
```

This moves chats from `tmp/` back to `new/` for retry.

## Output Structure

### Maildir Architecture

```
chat-exports/
└── deepseek/
    ├── new/          # Discovered chats queued for download
    ├── tmp/          # Currently downloading (atomic operations)
    └── cur/          # Fully downloaded chats
```

### Chat Export Format

Each chat is stored as a JSON file:

```json
{
  "metadata": {
    "chatId": "abc123",
    "url": "https://chat.deepseek.com/chat/abc123",
    "title": "Example Chat",
    "service": "DeepSeek",
    "discoveredAt": "2026-01-26T00:00:00.000Z",
    "lastSyncedAt": "2026-01-26T00:00:00.000Z",
    "messageCount": 10
  },
  "messages": [
    {
      "role": "user",
      "content": "Hello, DeepSeek!",
      "timestamp": "2026-01-26T00:00:00.000Z"
    },
    {
      "role": "assistant",
      "content": "Hello! How can I help you today?",
      "timestamp": "2026-01-26T00:00:01.000Z",
      "metadata": {
        "thinking": "User greeted me. I should respond politely.",
        "sources": [
          {
            "url": "https://example.com",
            "title": "Example Source"
          }
        ]
      }
    }
  ]
}
```

## Features Supported

### Core Features

- ✅ **Chat Discovery**: Lists all chats from sidebar
- ✅ **Message Extraction**: Extracts user and assistant messages
- ✅ **Bidirectional Scrolling**: Loads all messages via lazy loading
- ✅ **Incremental Sync**: Only downloads new/modified chats
- ✅ **Parallel Downloads**: Concurrent chat downloads with workers

### Advanced Features

- ✅ **DeepThink Mode**: Extracts extended reasoning into metadata
- ✅ **Search Mode**: Captures web sources and citations
- ✅ **File Attachments**: Extracts image and file metadata
- ✅ **Code Blocks**: Preserves code snippets as canvas content
- ⚠️ **Edit Detection**: Stub implementation (to be enhanced)

### Metadata Extraction

The adapter extracts rich metadata when available:

- **Thinking**: Extended reasoning from DeepThink mode
- **Sources**: Web sources with URLs and titles
- **Citations**: Inline citations [1], [2], etc.
- **Search Queries**: Search queries performed
- **Tools**: Tool invocations (web search, etc.)

## Troubleshooting

### No Chats Discovered

**Possible causes:**

1. Not logged in to DeepSeek
2. Sidebar not visible (try opening menu)
3. Chat link selector incorrect

**Solutions:**

1. Check browser profile has active DeepSeek session
2. Verify selector with browser DevTools
3. Update `config.chatLinkSelector` in `scripts/extractors/deepseek-adapter.ts`

### Messages Not Extracted

**Possible causes:**

1. Message selectors incorrect
2. Page not fully loaded
3. Lazy loading not triggered

**Solutions:**

1. Inspect message HTML in DevTools
2. Update selectors in `extractMessages()` method
3. Increase wait timeout in `loadAndExtractMessages()`

### Debugging

Enable verbose logging by checking the console output:

```bash
npx ts-node scripts/chat-sync.ts discover deepseek 2>&1 | tee deepseek-debug.log
```

Check the log for:

- "Navigating to..." - Initial page load
- "Extracting chat links..." - Chat discovery
- "Found X messages" - Message extraction
- Error messages with stack traces

## Selector Verification

### How to Verify Selectors

1. **Open DeepSeek in Browser**:

   ```bash
   chromium https://chat.deepseek.com
   ```

2. **Open DevTools** (F12 or Right-click → Inspect)

3. **Check Chat Links**:
   - In Console tab, run:
     ```javascript
     document.querySelectorAll('a[href^="/chat/"]');
     ```
   - Should return list of chat links
   - If empty, try alternative: `a[href*="/chat/"]`

4. **Check Message Containers**:
   - Open a chat
   - In Console, run:
     ```javascript
     document.querySelectorAll('[data-role]');
     // or
     document.querySelectorAll('[data-message-author-role]');
     ```
   - Should return message elements
   - Check their `data-role` or `data-message-author-role` attributes

5. **Update Selectors**:
   - Edit `scripts/extractors/deepseek-adapter.ts`
   - Update `config` object with correct selectors
   - Save and rerun

### Common Selector Patterns

If default selectors don't work, try these alternatives:

```typescript
// Chat links
chatLinkSelector: 'a[href*="/chat/"]'; // More permissive
chatLinkSelector: 'nav a, aside a'; // Limited to sidebar
chatLinkSelector: '.chat-item a'; // Class-based

// Messages
messageContainerSelector: 'div[class*="message"]';
messageContainerSelector: '[role="group"]';
messageContainerSelector: 'article';

// User messages
userMessageIndicator: 'button:has-text("Edit")';
userMessageIndicator: '[class*="user"]';
userMessageIndicator: '.user-message';

// Assistant messages
assistantMessageIndicator: 'button:has-text("Copy")';
assistantMessageIndicator: '[class*="assistant"]';
assistantMessageIndicator: '.bot-message';
```

## Performance Tips

### Optimize Download Speed

1. **Use Workers**: Parallel downloads are much faster

   ```bash
   npx ts-node scripts/chat-sync.ts download deepseek --workers 5
   ```

2. **Incremental Sync**: Skip already-downloaded chats

   ```bash
   npx ts-node scripts/chat-sync.ts sync deepseek --incremental
   ```

3. **Batch Processing**: Discover all, then download overnight
   ```bash
   npx ts-node scripts/chat-sync.ts discover deepseek
   # Later, when you have time:
   npx ts-node scripts/chat-sync.ts download deepseek --workers 3
   ```

### Reduce Memory Usage

If running out of memory with many chats:

1. Reduce worker count: `--workers 1` or `--workers 2`
2. Download in batches: manually move some `new/` files aside
3. Increase Node.js memory: `NODE_OPTIONS="--max-old-space-size=4096"`

## Integration with Other Tools

### Export to Mailbox Format

Convert DeepSeek exports to standard email format:

```bash
# Future feature - not yet implemented
npx ts-node scripts/export-to-mbox.ts deepseek
```

### Search Across Chats

Search all exported DeepSeek chats:

```bash
# Using ripgrep (very fast)
rg "search term" chat-exports/deepseek/cur/

# Using grep (slower)
grep -r "search term" chat-exports/deepseek/cur/
```

### Backup Exports

Backup your DeepSeek chat exports:

```bash
# Create tarball
tar czf deepseek-backup-$(date +%Y%m%d).tar.gz chat-exports/deepseek/

# Sync to remote server
rsync -avz chat-exports/deepseek/ user@server:/backups/deepseek/
```

## Migration from Legacy Format

If you have old DeepSeek exports in a different format:

```bash
# Dry run (preview changes)
npx ts-node scripts/chat-sync.ts migrate deepseek --dry-run

# Actual migration
npx ts-node scripts/chat-sync.ts migrate deepseek

# Remove legacy files after verification
npx ts-node scripts/chat-sync.ts migrate deepseek --remove-legacy
```

## Browser Profile Setup

### Default Profile

The adapter uses the default browser profile:

```
~/.local/share/agent-browser-profiles/default
```

### Custom Profile

To use a different profile:

1. **Create Profile**:

   ```bash
   mkdir -p ~/.local/share/agent-browser-profiles/deepseek
   ```

2. **Select it** on each command:

   ```bash
   npx ts-node scripts/chat-sync.ts sync deepseek --profile deepseek
   ```

3. **Log In**:
   - Open browser with profile
   - Log in to DeepSeek
   - Close browser (session saved)

## FAQ

### Q: How long does it take to export all chats?

**A**: Depends on chat count and message length. Rough estimates:

- 10 chats: ~2-5 minutes
- 100 chats: ~20-50 minutes
- 1000 chats: ~3-8 hours

Use `--workers 3` to speed up significantly.

### Q: Are attachments downloaded?

**A**: Metadata is extracted (filename, URL, type, size) but files are not downloaded yet. This will be added in a future update.

### Q: Does it work with DeepSeek's Chinese interface?

**A**: The adapter should work with both Chinese and English interfaces, as it uses structural selectors (data attributes, button positions) rather than text matching. However, this needs testing.

### Q: Can I run multiple services at once?

**A**: Yes! Run in separate terminals:

```bash
# Terminal 1
npx ts-node scripts/chat-sync.ts sync deepseek

# Terminal 2
npx ts-node scripts/chat-sync.ts sync chatgpt

# Terminal 3
npx ts-node scripts/chat-sync.ts sync claude
```

### Q: What if selectors change after a UI update?

**A**: DeepSeek may update their UI, breaking selectors. When this happens:

1. Check console output for errors
2. Verify selectors using DevTools (see "Selector Verification")
3. Update selectors in `scripts/extractors/deepseek-adapter.ts`
4. Submit a PR or file an issue

## Support

### Getting Help

1. **Check Logs**: Look for error messages in console output
2. **Verify Selectors**: Use browser DevTools to check HTML structure
3. **File Issue**: Report bugs on project repository
4. **Read Code**: The adapter code is heavily commented

### Common Error Messages

```
Error: No chats found
→ Check chat link selector, verify you're logged in

Error: Cannot find selector
→ UI may have changed, update selectors

Error: Timeout
→ Page took too long to load, increase timeout

Error: Message extraction failed
→ Message selectors may be incorrect
```

## Best Practices

1. **Test First**: Start with `discover` before full `sync`
2. **Incremental**: Use `--incremental` for regular syncs
3. **Backup**: Keep backups before running `migrate`
4. **Workers**: Use 2-3 workers for balance of speed and stability
5. **Verify**: Spot-check a few exported chats before assuming all are correct

## Roadmap

Future enhancements planned:

- [ ] Actual file attachment downloads
- [ ] Full edit history detection and export
- [ ] Canvas/Artifact extraction (if DeepSeek adds this feature)
- [ ] Message count detection for faster incremental sync
- [ ] Automatic selector fallback/retry
- [ ] Export to mbox format
- [ ] Web UI for browsing exports
- [ ] Search index for fast full-text search
