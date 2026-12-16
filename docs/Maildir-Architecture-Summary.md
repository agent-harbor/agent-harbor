# Maildir Architecture Implementation Summary

**Date**: 2026-01-25
**Status**: Architecture complete, integration pending

## Overview

Successfully redesigned the chat export system to use the **Maildir standard** (from email systems) for reliable, stateful, lock-free chat downloads.

## Why Maildir?

As you correctly observed: **downloading chats is not different from downloading emails**. Both need:

- Reliable delivery
- State management
- Incremental sync
- Crash recovery
- Concurrent access

Maildir solved these problems for email 30 years ago. We reuse that proven design.

## Architecture

### Directory Structure

```
chat-exports/
└── {service}/           # chatgpt, claude, gemini, grok, deepseek, kimi, chatzai
    ├── new/             # Chats discovered but not yet downloaded
    ├── tmp/             # Chats currently being downloaded
    └── cur/             # Chats fully downloaded
```

### State Transitions

All transitions use atomic filesystem operations (`fs.renameSync()`):

```
(none) → new/    # Discovery: create metadata stub
new/ → tmp/      # Claim: atomically move to in-progress
tmp/ → cur/      # Success: atomically move to complete
tmp/ → new/      # Failure: atomically move back to queue
```

### Key Benefits

✅ **Atomic operations** - State changes are crash-safe
✅ **Parallel downloads** - Multiple workers without locks
✅ **Resume capability** - Interrupted downloads recoverable
✅ **Incremental sync** - Only download new chats
✅ **Lock-free** - No coordination needed between processes

## Implementation

### Core Files Created

| File                                      | Purpose                                | Lines |
| ----------------------------------------- | -------------------------------------- | ----- |
| `scripts/chat-export-interfaces.ts`       | Shared type definitions and interfaces | 200   |
| `scripts/chat-sync.ts`                    | Maildir implementation and CLI         | 600   |
| `docs/Maildir-Chat-Export.md`             | Architecture documentation             | 400   |
| `docs/Chat-Export-Investigation-Guide.md` | DOM investigation guide                | 400   |
| `docs/Maildir-Architecture-Summary.md`    | This file                              | —     |

### Shared Abstractions

**Core Interfaces** (`chat-export-interfaces.ts`):

```typescript
interface ChatMetadata {
  chatId: string;
  url: string;
  title: string;
  service: string;
  discoveredAt: string;
}

interface ChatMessage {
  role: 'user' | 'assistant';
  content: string;
  timestamp?: string;
}

interface ChatExport {
  metadata: ChatMetadata;
  messages: ChatMessage[];
}

interface ServiceConfig {
  name: string;
  url: string;
  chatLinkSelector: string;
  chatUrlPattern: RegExp;
  // ... extraction hints
}

interface IChatServiceAdapter {
  listChats(page: Page): Promise<ChatMetadata[]>;
  extractMessages(page: Page, metadata: ChatMetadata): Promise<ChatMessage[]>;
}

interface IMaildirManager {
  addDiscoveredChat(metadata: ChatMetadata): void;
  claimChatForDownload(): { filename: string; metadata: ChatMetadata } | null;
  completeChatDownload(filename: string, chatExport: ChatExport): void;
  failChatDownload(filename: string): void;
  resumeInterrupted(): number;
  getStats(): MaildirStats;
}
```

**Extraction Patterns** (documented):

- `CUSTOM_ELEMENTS` - Web components (Gemini: user-query, model-response)
- `DATA_ATTRIBUTES` - Data attrs (ChatGPT: data-message-author-role)
- `BUTTON_PROXIMITY` - Button-based (Grok: Edit/Like buttons)
- `ARIA_ARTICLES` - Semantic HTML (Claude: articles with buttons)
- `CLASS_BASED` - Class names (.user-message, .assistant-message)

### ChatMaildir Class

**Core Methods**:

```typescript
class ChatMaildir implements IMaildirManager {
  // Add discovered chat to new/
  addDiscoveredChat(metadata: ChatMetadata): void;

  // Check if already downloaded/queued
  isChatDownloaded(chatId: string): boolean;
  isChatQueued(chatId: string): boolean;

  // Atomic state transitions
  claimChatForDownload(): { filename: string; metadata: ChatMetadata } | null;
  completeChatDownload(filename: string, chatExport: ChatExport): void;
  failChatDownload(filename: string): void;

  // Bulk operations
  resumeInterrupted(): number;

  // Statistics
  getStats(): { new: number; tmp: number; cur: number };
  listChats(directory: 'new' | 'tmp' | 'cur'): ChatMetadata[];
}
```

### CLI Commands

**File**: `scripts/chat-sync.ts`

```bash
# Discover all chats (add to new/)
npx ts-node scripts/chat-sync.ts discover chatgpt

# Download chats (from new/ to cur/)
npx ts-node scripts/chat-sync.ts download chatgpt [--workers N]

# Combined discover + download
npx ts-node scripts/chat-sync.ts sync gemini

# Resume interrupted downloads (tmp/ → new/)
npx ts-node scripts/chat-sync.ts resume grok

# Show statistics
npx ts-node scripts/chat-sync.ts stats claude
```

**Example Output**:

```
$ npx ts-node scripts/chat-sync.ts stats claude

Maildir statistics for claude:
  new/: 15 chats (queued for download)
  tmp/: 2 chats (currently downloading)
  cur/: 142 chats (fully downloaded)
  Total discovered: 159
```

## Status File Updates

### Main Status File

**Updated**: `docs/archive/milestone-status/Cloud-Automation.md`

**Changes**:

- Added "Phase 2: Maildir Architecture" section with milestones M-Export-Mail-0 through M-Export-Mail-6
- Documented Maildir directory structure and workflow
- Added shared abstractions section
- Updated references to point to new docs
- Marked Phase 1 (M-Export-0 through M-Export-4) as "Legacy Direct Export"
- Updated export statistics: Grok at 211/396 (53%)

**New Milestones**:

| Milestone       | Status      | Description                                  |
| --------------- | ----------- | -------------------------------------------- |
| M-Export-Mail-0 | ✅ Complete | Maildir architecture design and interfaces   |
| M-Export-Mail-1 | ✅ Complete | ChatMaildir core implementation              |
| M-Export-Mail-2 | ✅ Complete | CLI commands (discover/download/sync/resume) |
| M-Export-Mail-3 | ✅ Complete | Documentation                                |
| M-Export-Mail-4 | 🚧 Pending  | Integration with message extractors          |
| M-Export-Mail-5 | 🚧 Pending  | Parallel worker pool                         |
| M-Export-Mail-6 | 🚧 Pending  | Migration tool from legacy format            |

### Historical service designs

**Updated**:

- `DeepSeek.design.md`
- `Kimi.design.md`
- `ChatZAI.design.md`

**Changes** (all three files):

- Updated M-\*-8 (Chat Export) milestone to reference Maildir architecture
- Changed from `download-chats.ts` to `chat-sync.ts` commands
- Added `IChatServiceAdapter` implementation requirements
- Added references to:
  - `docs/Maildir-Chat-Export.md`
  - `scripts/chat-export-interfaces.ts`
  - `docs/Chat-Export-Investigation-Guide.md`
- Updated test commands to use new workflow:
  ```bash
  npx ts-node scripts/chat-sync.ts discover {service}
  npx ts-node scripts/chat-sync.ts download {service}
  npx ts-node scripts/chat-sync.ts sync {service} --limit 3
  ```

## Documentation Created

### 1. Maildir-Chat-Export.md

**Purpose**: Complete architecture and usage guide

**Contents**:

- Maildir overview and references
- Directory structure semantics
- Workflow (discovery → download → resume)
- All CLI commands with examples
- Parallel downloads architecture (future)
- Incremental sync patterns
- Error handling and recovery
- Comparison to old architecture
- Best practices
- Future enhancements

### 2. Chat-Export-Investigation-Guide.md

**Purpose**: Guide for discovering DOM selectors for new services

**Contents**:

- 4 common extraction patterns from existing services
- Investigation checklist (5 categories)
- Playwright MCP command reference
- Example investigation session
- Quick reference table
- Troubleshooting tips

### 3. Maildir-Architecture-Summary.md

**Purpose**: This file - high-level overview of changes

## Workflow Comparison

### Old Architecture (download-chats.ts)

```bash
# Download all chats (no state management)
npx ts-node scripts/download-chats.ts chatgpt

# Download specific chat
npx ts-node scripts/download-chats.ts chatgpt --chat "https://..."

# No resume capability
# No incremental sync
# No parallel downloads
```

### New Architecture (chat-sync.ts)

```bash
# Phase 1: Discovery (idempotent)
npx ts-node scripts/chat-sync.ts discover chatgpt

# Phase 2: Download (resumable, parallel-safe)
npx ts-node scripts/chat-sync.ts download chatgpt

# Or combined
npx ts-node scripts/chat-sync.ts sync chatgpt

# Resume after crash/interrupt
npx ts-node scripts/chat-sync.ts resume chatgpt

# Check progress
npx ts-node scripts/chat-sync.ts stats chatgpt
```

**Benefits**:

- ✅ Separate discovery from download
- ✅ State persisted on filesystem
- ✅ Can pause/resume
- ✅ Incremental updates (re-discover only finds new chats)
- ✅ Parallel downloads (future: multiple workers)
- ✅ Crash-safe

## Integration Status

### Completed ✅

- [x] Maildir architecture design
- [x] Core interfaces and types (`chat-export-interfaces.ts`)
- [x] ChatMaildir implementation
- [x] CLI commands (discover, download, sync, resume, stats)
- [x] Documentation (3 comprehensive guides)
- [x] Status file updates (main + 3 service files)
- [x] Tested: `stats` command works correctly

### Pending 🚧

- [ ] **Integration**: Wire up message extraction functions from `download-chats.ts`
  - Need to refactor extraction functions to use `IChatServiceAdapter` interface
  - Export functions from `download-chats.ts` for reuse
  - Import into `chat-sync.ts`

- [ ] **Testing**: Test full workflow with existing service
  - Run `discover` on ChatGPT/Claude
  - Run `download` to test end-to-end
  - Test `resume` after interruption
  - Verify JSON format matches schema

- [ ] **Parallel Workers**: Implement multi-process download pool
  - Worker process spawning
  - Load balancing across workers
  - Coordination (none needed - Maildir is lock-free!)

- [ ] **Migration**: Tool to convert legacy exports to Maildir format
  - Read old `{service}_{chatid}_{title}.json` files
  - Create Maildir structure
  - Move to `cur/` with proper naming

## Technical Highlights

### Atomic Operations

Uses `fs.renameSync()` which is atomic on POSIX systems:

- Either completes fully or not at all
- No partial state visible
- Safe for concurrent access

### Lock-Free Design

No locks needed because:

- Each file is independent
- `rename()` is atomic
- Claiming = atomically moving file
- No shared mutable state

This enables:

- High concurrency
- No deadlocks
- Simple implementation
- Distributed workers (future)

### Crash Safety

If process crashes:

- Discovery: `new/` contains all discovered chats
- Download: `tmp/` contains in-progress chats
- Run `resume` to move `tmp/` → `new/`
- Re-run `download` to retry

No data loss, no corruption.

## References

### Maildir Standard

- [cr.yp.to/proto/maildir.html](https://cr.yp.to/proto/maildir.html) - Original specification
- [Wikipedia: Maildir](https://en.wikipedia.org/wiki/Maildir) - Overview and history

### Project Files

- **Architecture**: `docs/Maildir-Chat-Export.md`
- **Interfaces**: `scripts/chat-export-interfaces.ts`
- **Implementation**: `scripts/chat-sync.ts`
- **Investigation**: `docs/Chat-Export-Investigation-Guide.md`
- **Current milestones**: [Cloud Sessions](../milestones/2026-11-19-Cloud-Sessions.milestones.org) (LEGACY-M10)

### Historical adapter references

- `electron-app/src/main/browser-automation/adapters/docs/DeepSeek.design.md`
- `electron-app/src/main/browser-automation/adapters/docs/Kimi.design.md`
- `electron-app/src/main/browser-automation/adapters/docs/ChatZAI.design.md`

## Next Steps

1. **Integration** - Wire up message extraction (highest priority)
2. **Testing** - Test full workflow with existing service
3. **Parallel Workers** - Implement worker pool for speed
4. **Migration** - Convert legacy exports to Maildir

## Conclusion

The Maildir architecture provides a robust, proven foundation for chat exports. By reusing a 30-year-old email standard, we get:

- Reliable state management
- Crash recovery
- Parallel processing
- Incremental sync
- Zero locks
- Simple implementation

The architecture is complete and documented. Integration with existing extraction logic is the next step.
