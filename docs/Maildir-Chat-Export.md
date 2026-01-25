# Maildir-Based Chat Export Architecture

## Overview

The chat export system uses the **Maildir format** for managing chat downloads. This provides:

- **Atomic operations** - State transitions are crash-safe
- **Parallel downloads** - Multiple workers can safely download concurrently
- **Resume capability** - Interrupted downloads can be resumed
- **Incremental sync** - Only download new chats
- **Lock-free operation** - No locking needed for concurrent access

## Maildir References

- [Maildir specification (cr.yp.to)](https://cr.yp.to/proto/maildir.html)
- [Wikipedia: Maildir](https://en.wikipedia.org/wiki/Maildir)

## Directory Structure

```
chat-exports/
└── {service}/               # chatgpt, claude, gemini, grok, etc.
    ├── new/                 # Chats discovered but not yet downloaded
    ├── tmp/                 # Chats currently being downloaded
    └── cur/                 # Chats fully downloaded
```

### Directory Semantics

| Directory | Purpose     | Contains                               |
| --------- | ----------- | -------------------------------------- |
| `new/`    | Queue       | Metadata stubs for unddownloaded chats |
| `tmp/`    | In-progress | Chats being actively downloaded        |
| `cur/`    | Complete    | Full chat exports with all messages    |

## File Naming Convention

Following Maildir convention, files are named:

```
{timestamp}.{chatid}.{service}
```

**Example**: `1737798000000.a645b567-dde3-4c66-91ba-287e0d74fe2b.claude`

- `timestamp`: Unix timestamp (ms) when chat was discovered
- `chatid`: Sanitized chat ID (`:` and `/` replaced with `_`)
- `service`: Service name (chatgpt, claude, etc.)

## Workflow

### 1. Discovery Phase

**Command**: `npx ts-node scripts/chat-sync.ts discover {service}`

**What it does**:

1. Launches browser with authenticated profile
2. Lists all chats from the service
3. Creates metadata stub files in `new/` for each undiscovered chat
4. Skips chats already in `cur/` or `new/`

**Output**:

```json
{
  "chatId": "a645b567-dde3-4c66-91ba-287e0d74fe2b",
  "url": "https://claude.ai/chat/a645b567-dde3-4c66-91ba-287e0d74fe2b",
  "title": "Chat about Maildir architecture",
  "service": "Claude",
  "discoveredAt": "2026-01-25T10:00:00.000Z"
}
```

### 2. Download Phase

**Command**: `npx ts-node scripts/chat-sync.ts download {service}`

**What it does**:

1. Claims a chat from `new/` by atomically moving to `tmp/`
2. Downloads chat messages
3. Writes full export to file in `tmp/`
4. Atomically moves from `tmp/` to `cur/`
5. On error: Moves from `tmp/` back to `new/` for retry

**Output** (in `cur/`):

```json
{
  "metadata": {
    "chatId": "a645b567-dde3-4c66-91ba-287e0d74fe2b",
    "url": "https://claude.ai/chat/a645b567-dde3-4c66-91ba-287e0d74fe2b",
    "title": "Chat about Maildir architecture",
    "service": "Claude",
    "discoveredAt": "2026-01-25T10:00:00.000Z"
  },
  "messages": [
    {
      "role": "user",
      "content": "Explain the Maildir format"
    },
    {
      "role": "assistant",
      "content": "Maildir uses three directories: new/, tmp/, and cur/..."
    }
  ]
}
```

### 3. State Transitions

```
Discovery:  (none) → new/
Claim:      new/ → tmp/         (atomic rename)
Complete:   tmp/ → cur/         (atomic rename)
Fail:       tmp/ → new/         (atomic rename)
Resume:     tmp/ → new/         (bulk move)
```

All state transitions use `fs.renameSync()`, which is atomic on the same filesystem.

## Commands

### discover

List and discover chats from a service.

```bash
npx ts-node scripts/chat-sync.ts discover chatgpt
```

**Options**: None

**Use cases**:

- Initial discovery of all chats
- Incremental discovery (finds new chats only)
- Re-discovery after service changes

### download

Download chats from `new/` to `cur/`.

```bash
npx ts-node scripts/chat-sync.ts download claude
```

**Options**:

- `--workers N` - Number of parallel workers (future)

**Use cases**:

- Download queued chats
- Continue after interrupt
- Batch download

### sync

Combined discover + download.

```bash
npx ts-node scripts/chat-sync.ts sync gemini
```

**Use cases**:

- One-command full sync
- Scheduled updates
- Initial setup

### resume

Move interrupted downloads back to queue.

```bash
npx ts-node scripts/chat-sync.ts resume grok
```

**What it does**:

- Moves all files from `tmp/` → `new/`
- Allows re-downloading failed chats

**Use cases**:

- After crash or Ctrl-C
- Before retry after errors
- Clean up stuck downloads

### stats

Show Maildir statistics.

```bash
npx ts-node scripts/chat-sync.ts stats claude
```

**Output**:

```
Maildir statistics for claude:
  new/: 15 chats (queued for download)
  tmp/: 2 chats (currently downloading)
  cur/: 142 chats (fully downloaded)
  Total discovered: 159
```

**Use cases**:

- Check progress
- Verify completion
- Monitor queues

## Parallel Downloads (Future)

The Maildir architecture supports parallel downloads:

```bash
# Terminal 1
npx ts-node scripts/chat-sync.ts download chatgpt --workers 1

# Terminal 2 (simultaneously)
npx ts-node scripts/chat-sync.ts download chatgpt --workers 1

# Terminal 3 (simultaneously)
npx ts-node scripts/chat-sync.ts download chatgpt --workers 1
```

Each worker:

1. Claims a chat from `new/` (atomic move to `tmp/`)
2. Downloads independently
3. No coordination or locking needed

The atomic `rename()` operation prevents two workers from claiming the same chat.

## Incremental Sync

To sync only new chats:

```bash
# Day 1: Full sync
npx ts-node scripts/chat-sync.ts sync chatgpt

# Day 2: Only new chats
npx ts-node scripts/chat-sync.ts discover chatgpt  # Finds 5 new chats
npx ts-node scripts/chat-sync.ts download chatgpt  # Downloads only those 5
```

The `addDiscoveredChat()` method skips chats already in `cur/` or `new/`, ensuring:

- No duplicate downloads
- Efficient incremental updates
- Idempotent discovery

## Error Handling

### Network Errors

If download fails (network error, timeout, etc.):

- Chat moves from `tmp/` → `new/`
- Next run will retry

### Crash / Kill

If process crashes or is killed:

- Chats remain in `tmp/`
- Run `resume` command to move `tmp/` → `new/`
- Then `download` to retry

### Partial Downloads

Currently, downloads are all-or-nothing:

- Either full chat export written to `cur/`
- Or failure moves back to `new/`

Future: Could implement resume from partial state using checkpoint markers.

## Comparison to Old Architecture

| Feature         | Old (download-chats.ts) | New (Maildir)       |
| --------------- | ----------------------- | ------------------- |
| Discovery       | Immediate download      | Separate phase      |
| Parallelization | No                      | Yes (multi-process) |
| Resume          | No                      | Yes                 |
| Incremental     | Manual --limit          | Automatic           |
| State tracking  | None                    | Filesystem          |
| Crash recovery  | Re-download all         | Resume from queue   |

## Migration

To migrate from old exports to Maildir:

```bash
# Old format: chat-exports/{service}_{chatid}_{title}.json
# New format: chat-exports/{service}/cur/{timestamp}.{chatid}.{service}

# Migration script (to be created):
npx ts-node scripts/migrate-to-maildir.ts chatgpt
```

## Implementation

**Core files**:

- `scripts/chat-sync.ts` - Main CLI and Maildir implementation
- `scripts/chat-maildir.ts` - Standalone ChatMaildir class (unused, kept for reference)

**Key classes**:

- `ChatMaildir` - Manages directories and state transitions
- Service configs - Same as download-chats.ts

**Integration points**:

- Message extraction functions (TODO: import from download-chats.ts)
- Browser automation (shared with download-chats.ts)
- Compositor detection (shared)

## Best Practices

1. **Run discovery regularly** - To find new chats
2. **Use resume after errors** - Clean up `tmp/` before retry
3. **Check stats** - Monitor progress
4. **Parallel downloads** - Run multiple workers for speed (when implemented)
5. **Incremental sync** - Only download what's new

## Future Enhancements

- [ ] Parallel worker pool implementation
- [ ] Resume from partial chat download (checkpoint markers)
- [ ] Compression for archived chats
- [ ] Migration tool from old format
- [ ] Watch mode (continuous sync)
- [ ] Maildir++ folders (organize by date, service, etc.)
- [ ] Soft delete (move to trash folder instead of rm)
- [ ] Deduplication (detect identical chats)

## Technical Details

### Why Maildir?

Email and chat are similar:

- Both are collections of messages
- Both need reliable delivery
- Both benefit from incremental sync
- Both need crash recovery

Maildir solved these problems for email 30 years ago. We reuse that proven design.

### Atomic Operations

On POSIX systems, `rename()` within the same filesystem is atomic:

- Either completes fully or not at all
- No partial state visible
- Safe for concurrent access

This makes state transitions reliable even with:

- Multiple processes
- System crashes
- Network interruptions

### Lock-Free Design

No locks needed because:

- Each file is independent
- `rename()` is atomic
- Claiming = moving file (atomic)
- No shared state to protect

This enables:

- High concurrency
- No deadlocks
- Simple implementation
