# Maildir Architecture - Implementation Status

**Last Updated**: 2026-01-25
**Grok Export Progress**: 265/396 (67% complete, using old architecture)

## TL;DR

**Status**: Architecture designed, core classes implemented, **but NOT integrated with existing extraction logic yet**.

**Current State**:

- ✅ Maildir architecture fully designed and documented
- ✅ Core `ChatMaildir` class implemented
- ✅ CLI skeleton implemented (`discover`, `download`, `sync`, `resume`, `stats`)
- ✅ Type definitions and interfaces complete
- ❌ **Message extraction NOT integrated** (returns empty arrays)
- ❌ **Existing scripts NOT adapted** (download-chats.ts still uses old architecture)
- ❌ **Not tested end-to-end** (only `stats` command tested)

**Reality**: We have **TWO SEPARATE SYSTEMS** that don't talk to each other yet.

## What Works Right Now

### 1. Stats Command ✅

```bash
$ npx ts-node scripts/chat-sync.ts stats chatgpt

Maildir statistics for chatgpt:
  new/: 0 chats (queued for download)
  tmp/: 0 chats (currently downloading)
  cur/: 0 chats (fully downloaded)
  Total discovered: 0
```

**What it does**:

- Creates directory structure (new/, tmp/, cur/)
- Counts files in each directory
- Shows statistics

**Status**: ✅ **Fully working**

### 2. ChatMaildir Class ✅

**File**: `scripts/chat-sync.ts` (lines 26-196)

**Implemented methods**:

- ✅ `ensureDirectories()` - Creates new/, tmp/, cur/
- ✅ `generateFilename()` - Creates Maildir-compliant filenames
- ✅ `parseFilename()` - Extracts chat ID from filename
- ✅ `addDiscoveredChat()` - Adds metadata stub to new/
- ✅ `isChatDownloaded()` - Checks if in cur/
- ✅ `isChatQueued()` - Checks if in new/
- ✅ `claimChatForDownload()` - Atomic new/ → tmp/
- ✅ `completeChatDownload()` - Atomic tmp/ → cur/
- ✅ `failChatDownload()` - Atomic tmp/ → new/
- ✅ `resumeInterrupted()` - Bulk tmp/ → new/
- ✅ `getStats()` - Count files
- ✅ `listChats()` - List chats in directory

**Status**: ✅ **Core logic implemented**, untested in full workflow

### 3. Type Definitions ✅

**File**: `scripts/chat-export-interfaces.ts`

All interfaces defined:

- ✅ `ChatMetadata`, `ChatMessage`, `ChatExport`
- ✅ `ServiceConfig`, `IChatServiceAdapter`, `IMaildirManager`
- ✅ `MessageExtractionPattern`, `ExtractionMetadata`
- ✅ `BrowserOptions`, `DownloadOptions`

**Status**: ✅ **Complete**

## What Does NOT Work Yet

### 1. Discover Command ❌

**File**: `scripts/chat-sync.ts` (lines 334-417)

**Current state**:

```typescript
async function discoverChats(service: string): Promise<void> {
  // Browser automation: ✅ Implemented
  // List all chats: ✅ Implemented (copied from download-chats.ts)
  // Add to Maildir: ✅ Implemented

  const chats = await listAllChats(page, config); // ✅ Should work
  maildir.addDiscoveredChat(metadata); // ✅ Works
}
```

**Status**: 🟡 **Probably works, but untested**

**Missing**: Full end-to-end test

### 2. Download Command ❌

**File**: `scripts/chat-sync.ts` (lines 419-433)

**Current state**:

```typescript
async function downloadChat(
  page: Page,
  config: ServiceConfig,
  metadata: ChatMetadata,
): Promise<ChatMessage[]> {
  // This is a placeholder - you'll need to import the actual extraction functions
  console.log(`  Downloading messages for ${metadata.chatId}...`);

  await page.goto(metadata.url, { waitUntil: 'networkidle', timeout: 60000 });
  await page.waitForTimeout(2000);

  // Placeholder: return empty for now
  // TODO: Import extractMessages from download-chats.ts
  return []; // ❌ NOT IMPLEMENTED
}
```

**Status**: ❌ **NOT FUNCTIONAL** - Returns empty message arrays

**Missing**: Integration with message extractors from `download-chats.ts`:

- `extractChatGPTMessages()`
- `extractClaudeMessages()`
- `extractGeminiMessages()`
- `extractGrokMessages()`

### 3. Existing Scripts NOT Adapted ❌

**File**: `scripts/download-chats.ts` (1200 lines)

**Status**: ❌ **Completely separate** from Maildir architecture

**Current behavior**:

- Still uses direct download (no state management)
- All exports so far use this old script
- Grok export (265/396) uses old architecture

**Required changes**:

1. Extract message extraction functions into reusable modules
2. Implement `IChatServiceAdapter` for each service
3. Either:
   - **Option A**: Refactor download-chats.ts to use Maildir
   - **Option B**: Deprecate download-chats.ts, complete chat-sync.ts

## Integration Plan

### Step 1: Extract Message Extractors (Priority: HIGH)

**Goal**: Make extraction functions reusable

**Tasks**:

1. Create `scripts/extractors/chatgpt-adapter.ts`
2. Create `scripts/extractors/claude-adapter.ts`
3. Create `scripts/extractors/gemini-adapter.ts`
4. Create `scripts/extractors/grok-adapter.ts`

**Example**:

```typescript
// scripts/extractors/chatgpt-adapter.ts
import type { Page } from 'playwright';
import type { IChatServiceAdapter, ChatMetadata, ChatMessage } from '../chat-export-interfaces';

export class ChatGPTAdapter implements IChatServiceAdapter {
  readonly config: ServiceConfig = {
    name: 'ChatGPT',
    url: 'https://chatgpt.com',
    chatLinkSelector: 'a[href^="/c/"]',
    chatUrlPattern: /\/c\/([a-zA-Z0-9-]+)/,
  };

  async listChats(page: Page): Promise<ChatMetadata[]> {
    // Move logic from download-chats.ts
  }

  async extractMessages(page: Page, metadata: ChatMetadata): Promise<ChatMessage[]> {
    // Move extractChatGPTMessages() logic here
  }
}
```

### Step 2: Wire Up chat-sync.ts (Priority: HIGH)

**Goal**: Make download command functional

**Changes to `chat-sync.ts`**:

```typescript
import { ChatGPTAdapter } from './extractors/chatgpt-adapter';
import { ClaudeAdapter } from './extractors/claude-adapter';
import { GeminiAdapter } from './extractors/gemini-adapter';
import { GrokAdapter } from './extractors/grok-adapter';

const adapters: Record<string, IChatServiceAdapter> = {
  chatgpt: new ChatGPTAdapter(),
  claude: new ClaudeAdapter(),
  gemini: new GeminiAdapter(),
  grok: new GrokAdapter(),
};

async function downloadChat(
  page: Page,
  config: ServiceConfig,
  metadata: ChatMetadata,
): Promise<ChatMessage[]> {
  const adapter = adapters[metadata.service.toLowerCase()];
  return await adapter.extractMessages(page, metadata);
}
```

### Step 3: Test End-to-End (Priority: HIGH)

**Goal**: Verify full workflow

**Tests**:

```bash
# Test with ChatGPT
npx ts-node scripts/chat-sync.ts discover chatgpt
npx ts-node scripts/chat-sync.ts stats chatgpt       # Should show chats in new/
npx ts-node scripts/chat-sync.ts download chatgpt
npx ts-node scripts/chat-sync.ts stats chatgpt       # Should show chats in cur/

# Verify JSON format
cat chat-exports/chatgpt/cur/*.chatgpt | jq .
```

### Step 4: Deprecate Old Architecture (Priority: MEDIUM)

**Options**:

**Option A**: Keep both

- `download-chats.ts` - Legacy, direct download
- `chat-sync.ts` - New, Maildir-based

**Option B**: Migrate everything

- Deprecate `download-chats.ts`
- Move all users to `chat-sync.ts`
- Add migration tool for old exports

## Effort Estimate

### To Make It Functional (Minimum Viable)

**Time**: ~4-6 hours

**Tasks**:

1. Extract ChatGPT adapter (~1 hour)
2. Extract Claude adapter (~1 hour)
3. Extract Gemini adapter (~1 hour)
4. Extract Grok adapter (~1 hour)
5. Wire up chat-sync.ts (~1 hour)
6. Test end-to-end (~1 hour)

### To Fully Replace Old System

**Time**: ~8-12 hours

**Additional tasks**: 7. Parallel worker pool (~2 hours) 8. Migration tool (~2 hours) 9. Update all documentation (~1 hour) 10. Comprehensive testing (~2 hours)

## Current Situation Summary

**What We Have**:

- ✅ Well-designed architecture (Maildir)
- ✅ Complete documentation (3 guides)
- ✅ Core classes implemented
- ✅ Type definitions and interfaces
- ✅ CLI skeleton

**What We're Missing**:

- ❌ Message extraction integration (~5 hours work)
- ❌ End-to-end testing (~1 hour)
- ❌ Adapter refactoring (~4 hours)

**Analogy**:

- We built the **house frame** (architecture)
- We wrote the **blueprints** (documentation)
- We haven't **connected the plumbing** (message extractors)

## Recommendations

### Option 1: Finish Integration Now

**Pros**:

- Get benefits immediately (resume, parallel, incremental)
- Test architecture before adding new services
- Clean foundation for DeepSeek/Kimi/ChatZAI

**Cons**:

- Grok export still running (can't test with shared profile)
- 4-6 hours of work

**Timeline**:

1. Wait for Grok export to complete (~1.5 hours remaining)
2. Extract and test ChatGPT adapter (1-2 hours)
3. Test full workflow (1 hour)
4. Extract remaining adapters (3 hours)

### Option 2: Continue with New Services Investigation

**Pros**:

- Grok export can complete in background
- Make progress on DeepSeek/Kimi/ChatZAI
- Validate architecture design with new services

**Cons**:

- Maildir architecture remains untested
- Two systems in parallel (confusing)

**Timeline**:

1. Investigate DeepSeek/Kimi/ChatZAI (2-3 hours)
2. Come back to integration later

### Option 3: Parallel Development

**If you have multiple workers**:

- Worker 1: Finish Maildir integration
- Worker 2: Investigate new services
- Requires coordination

## My Recommendation

**Wait for Grok export to complete**, then:

1. Extract ChatGPT adapter (quick win, ~1 hour)
2. Test full Maildir workflow with ChatGPT
3. If successful, extract remaining adapters
4. Then proceed to new services with validated architecture

**Why**: Better to validate the architecture with existing services before building new ones on top of it.

## Status: Architecture vs Implementation

```
                     ┌─────────────────────────────────┐
                     │  Maildir Architecture           │
                     │  ✅ 100% Designed                │
                     │  ✅ 100% Documented              │
                     │  ✅ 60% Implemented              │
                     │  ❌ 0% Tested End-to-End         │
                     │  ❌ 0% Integrated                │
                     └─────────────────────────────────┘
                                  │
                    ┌─────────────┴─────────────┐
                    │                           │
           ┌────────▼────────┐         ┌────────▼─────────┐
           │  Core Classes   │         │  Message Extract │
           │  ✅ Implemented  │         │  ❌ Not Wired Up  │
           │  ✅ Untested     │         │  ❌ Separate Code │
           └─────────────────┘         └──────────────────┘
```

## Conclusion

**Answer to your question**:

- **Architecture**: ✅ Designed and documented
- **Core implementation**: ✅ Done (ChatMaildir class, CLI skeleton)
- **Integration**: ❌ **NOT done yet** - message extractors not wired up
- **Existing scripts**: ❌ **NOT adapted** - download-chats.ts unchanged
- **Testing**: ❌ **Minimal** - only `stats` command tested

**Bottom line**: We have a **prototype** that needs **4-6 hours of integration work** to become functional.
