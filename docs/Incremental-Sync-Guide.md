# Incremental Sync Guide

This guide explains how to use the incremental sync feature to efficiently update your chat exports without re-downloading everything.

## Overview

Incremental sync allows you to:

- **Detect new chats**: Find chats created since your last sync
- **Detect updates**: Identify chats with new messages
- **Efficient updates**: Only download what changed, not full re-exports

## How It Works

### Metadata Tracking

Each exported chat now includes additional metadata fields:

```json
{
  "metadata": {
    "chatId": "abc123",
    "url": "https://chatgpt.com/c/abc123",
    "title": "My Chat",
    "service": "ChatGPT",
    "discoveredAt": "2026-01-25T10:00:00.000Z",
    "lastSyncedAt": "2026-01-25T10:05:00.000Z",
    "messageCount": 42,
    "updatedAt": "2026-01-25T10:05:00.000Z"
  },
  "messages": [...]
}
```

- `lastSyncedAt`: ISO timestamp of last successful sync
- `messageCount`: Number of messages in the chat
- `updatedAt`: ISO timestamp of last update
- `incompleteArtifacts`: the parts of the export that failed to extract (for example
  `{"kind": "research", "messageIndex": 7}`); absent or empty when the export is complete

### Change Detection

During incremental discovery, the system:

1. Lists all chats from the service
2. For each chat:
   - If **new**: Adds to download queue
   - If **existing**: Compares the change evidence the service gives (the message count from
     the list or from `getQuickMetadata()`, and the last-activity time where the list shows
     one) with the stored values
     - **Changed**: some evidence differs. Queues for update
     - **Incomplete**: the stored export lists `incompleteArtifacts`. Queues for update, so a
       failed extraction is retried without any change upstream
     - **Stale**: nothing differs and nothing is incomplete, but `lastSyncedAt` is older than the revalidation age
       (`--revalidate-after <days>`, default 7). Queues for update, because equal or missing
       evidence cannot show that content did not change (an answer regenerated in place keeps
       its count)
     - **Unchanged**: every piece of evidence is available and equal, and the chat is within
       the revalidation age. Skips
     - **Unknown**: no evidence is available, and the chat is within the revalidation age.
       Skips this run and is reported as unknown, never as unchanged

A chat is never kept for longer than the revalidation age on the strength of missing or equal
evidence alone.

### Atomic Updates

When a chat needs updating:

1. Downloads fresh messages
2. Writes to `tmp/` directory
3. Atomically renames to `cur/` (overwrites old version)
4. Updates `lastSyncedAt`, `messageCount`, and `updatedAt`

This ensures:

- No partial updates
- Consistent state
- Update history tracking

## Usage

### Initial Sync (Full Mode)

First time syncing a service:

```bash
# Discover and download all chats
npx ts-node scripts/chat-sync.ts sync chatgpt
```

This creates the Maildir structure:

```
chat-exports/
└── chatgpt/
    ├── new/     # Queued for download
    ├── tmp/     # Currently downloading
    └── cur/     # Fully downloaded
```

### Incremental Sync

After initial sync, use incremental mode to detect changes:

```bash
# Discover new/updated chats only
npx ts-node scripts/chat-sync.ts sync chatgpt --incremental
```

This will:

- Queue new chats for download
- Queue changed chats, and chats last synced longer ago than `--revalidate-after`, for
  re-download
- Skip the rest, reporting how many were unchanged and how many unknown

### Parallel Incremental Sync

For faster updates, use multiple workers:

```bash
# Incremental sync with 3 parallel workers
npx ts-node scripts/chat-sync.ts sync chatgpt --incremental --workers 3
```

### Discovery Only

To check for changes without downloading:

```bash
# List changes without downloading
npx ts-node scripts/chat-sync.ts discover chatgpt --incremental
```

Output:

```
=== Incremental Discovery Summary ===
New chats: 2
Updated chats: 3
Unchanged chats: 47
Skipped chats: 0
Maildir stats: new=5 tmp=0 cur=47
```

### Download Changes

After discovery, download the changes:

```bash
# Download queued chats (new + updated)
npx ts-node scripts/chat-sync.ts download chatgpt --workers 3
```

## Limitations

### Message Count Availability

Not all services expose message counts in their chat list UI. Current behavior:

- **ChatGPT**: Message count not in list UI
  - Incremental sync requires loading chat pages (slower)
  - Or use heuristic approach (skip detection)

- **Claude**: Message count not in list UI
  - Same limitations as ChatGPT

- **Gemini**: Message count not in list UI
  - Same limitations as ChatGPT

- **Grok**: Message count not in list UI
  - Same limitations as ChatGPT

### Workarounds

**Option 1: Quick metadata fetch** (if adapter supports):

```typescript
// Service adapter can implement getQuickMetadata()
async getQuickMetadata(page: Page, metadata: ChatMetadata): Promise<ChatMetadata> {
  // Navigate to chat and quickly extract count
  // without downloading full message content
  const count = await this.getMessageCount(page);
  return { ...metadata, messageCount: count };
}
```

**Option 2: Use last activity timestamp** (future enhancement):

Instead of message count, use last activity time as proxy:

- If last activity > lastSyncedAt: Queue for update
- More reliable but less precise

**Option 3: Full re-sync periodically**:

```bash
# Full sync once a week
npx ts-node scripts/chat-sync.ts sync chatgpt

# Incremental sync daily
npx ts-node scripts/chat-sync.ts sync chatgpt --incremental
```

## Examples

### Scenario 1: Daily Incremental Sync

```bash
# Initial setup (once)
npx ts-node scripts/chat-sync.ts sync chatgpt

# Daily incremental sync (cron job)
0 2 * * * cd /path/to/cloud-automation && npx ts-node scripts/chat-sync.ts sync chatgpt --incremental --workers 2
```

### Scenario 2: Check for Updates

```bash
# Check what changed without downloading
npx ts-node scripts/chat-sync.ts discover claude --incremental

# Review the changes, then download
npx ts-node scripts/chat-sync.ts download claude --workers 3
```

### Scenario 3: Resume Interrupted Sync

```bash
# If sync was interrupted, resume it
npx ts-node scripts/chat-sync.ts resume chatgpt
npx ts-node scripts/chat-sync.ts download chatgpt --workers 3
```

## Backward Compatibility

Incremental sync is fully backward compatible:

- **Old exports** (without new metadata fields):
  - Can still be read
  - Message count falls back to counting messages array
  - Next update adds new metadata fields

- **Mixed format** (some old, some new):
  - System handles both formats gracefully
  - Old exports gradually updated to new format

- **No migration required**:
  - Existing exports work as-is
  - New fields added on next sync

## Troubleshooting

### Many chats reported as "unknown"

**Cause**: Message count not available from service or old export format. These chats are
re-downloaded once their last sync is older than `--revalidate-after`.

**Solution**:

1. Re-download chat to populate metadata:

   ```bash
   # Force re-download specific chat
   rm chat-exports/chatgpt/cur/*chatid*
   npx ts-node scripts/chat-sync.ts discover chatgpt
   npx ts-node scripts/chat-sync.ts download chatgpt
   ```

2. Or implement `getQuickMetadata()` in the service's adapter

### Incremental sync slower than expected

**Cause**: Service doesn't expose message counts in chat list, requiring page loads.

**Solution**:

1. Use fewer workers to avoid rate limiting
2. Run during off-peak hours
3. Consider full sync less frequently

### Chat appears updated but isn't

**Cause**: Message count changed but content is the same (e.g., message deleted then re-added).

**Impact**: Minor - chat re-downloaded unnecessarily but state remains consistent.

**Mitigation**: Future enhancement could use content hashing for more precise detection.

## Testing

Run the test suite to verify incremental sync functionality:

```bash
npx tsx scripts/test-incremental-sync.ts
```

This tests:

- Metadata field population
- Message count retrieval
- Atomic updates
- Change detection
- Backward compatibility
- Multiple updates

## Future Enhancements

Potential improvements to incremental sync:

1. **Content hashing**: Hash message content to detect changes beyond count
2. **Timestamp-based detection**: Use last activity time instead of message count
3. **Partial downloads**: Download only new messages, not full chat
4. **Delta exports**: Store only changes, not full snapshots
5. **Compression**: Compress old exports to save space

## References

- Architecture: [Maildir-Chat-Export.md](./Maildir-Chat-Export.md)
- Interfaces: [../scripts/chat-export-interfaces.ts](../scripts/chat-export-interfaces.ts)
- Implementation: [../scripts/chat-sync.ts](../scripts/chat-sync.ts)
- Tests: [../scripts/test-incremental-sync.ts](../scripts/test-incremental-sync.ts)
