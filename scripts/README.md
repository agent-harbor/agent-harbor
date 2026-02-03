# Chat Extraction Tools

Unified utilities for extracting chat threads from various AI services (ChatGPT, Claude, Gemini, Grok, DeepSeek, Kimi, ChatZAI).

## Features

- **Unified extraction**: Single codebase extracts from 7 different AI services
- **Complete content types**: Messages, canvas documents, research documents, and file attachments
- **Browser profiles**: Reusable authentication sessions across services
- **Maildir workflow**: Distributed, lock-free download queue for bulk exports
- **Parallel workers**: Concurrent downloads with isolated browser contexts
- **Simple CLI**: Test single thread extraction with one command

## Supported Services

| Service  | Messages | Canvas/Artifacts | Research | Attachments |
| -------- | -------- | ---------------- | -------- | ----------- |
| ChatGPT  | ✅       | ✅               | ✅       | ✅          |
| Claude   | ✅       | ✅               | ❌       | ✅          |
| Gemini   | ✅       | ❌               | ✅       | ✅          |
| Grok     | ✅       | ❌               | ❌       | ✅          |
| DeepSeek | ✅       | ❌               | ❌       | ✅          |
| Kimi     | ✅       | ❌               | ❌       | ✅          |
| ChatZAI  | ✅       | ❌               | ❌       | ✅          |

### Content Types Explained

- **Messages**: Standard chat messages (user prompts + assistant responses)
- **Canvas/Artifacts**: Side-by-side documents (ChatGPT Canvas, Claude Artifacts)
- **Research**: Deep research reports (ChatGPT Deep Research, Gemini Deep Research)
- **Attachments**: Uploaded files (images, PDFs, documents)

## Quick Start

### 1. Set up browser profile

Create an agent browser profile and log in to the services you want to extract from:

```bash
# Create profile and launch browser for manual login
just launch-browser-profile zahary

# Log in to ChatGPT, Claude, Gemini, etc. in the browser
# Browser stays open with infinite timeout - close it when done
```

The profile is saved at:

- **macOS**: `~/Library/Application Support/agent-profiles/zahary/`
- **Linux**: `~/.local/share/agent-profiles/zahary/`
- **Windows**: `%APPDATA%\agent-profiles\zahary\`

### 2. Set default profile (optional)

```bash
export AGENT_BROWSER_PROFILE=zahary
```

Or pass `--profile zahary` to commands.

### 3. Extract a single thread

```bash
# ChatGPT thread
npx tsx scripts/test-single-thread.ts chatgpt https://chatgpt.com/c/abc123

# Claude conversation
npx tsx scripts/test-single-thread.ts claude https://claude.ai/chat/def456

# Gemini chat
npx tsx scripts/test-single-thread.ts gemini https://gemini.google.com/app/ghi789

# With specific profile
npx tsx scripts/test-single-thread.ts chatgpt <url> --profile zahary

# Visible browser (for debugging)
npx tsx scripts/test-single-thread.ts claude <url> --visible

# Extract only specific content types
npx tsx scripts/test-single-thread.ts chatgpt <url> --no-canvas --no-attachments
```

Output is saved to `./test-exports/{service}/`:

```
test-exports/
└── chatgpt/
    ├── cur/
    │   ├── 1234567890.abc123.chatgpt       # Thread metadata + messages
    │   ├── canvas/
    │   │   └── abc123/
    │   │       ├── canvas-1-react-component.tsx
    │   │       └── canvas-2-python-script.py
    │   ├── research/
    │   │   └── abc123/
    │   │       └── research-1-market-analysis.md
    │   └── attachments/
    │       └── abc123/
    │           ├── diagram.png
    │           └── report.pdf
    └── metadata.json
```

## Maildir Workflow (Bulk Exports)

For exporting many threads, use the maildir workflow with `chat-sync.ts`:

### Architecture

The maildir workflow uses a distributed queue structure:

```
chat-exports/
└── chatgpt/
    ├── new/        # Discovered threads (not yet downloaded)
    ├── tmp/        # In-progress downloads
    └── cur/        # Completed downloads with all content
```

### Commands

#### Discover threads

Discover all threads from a service and add them to the queue:

```bash
npx tsx scripts/chat-sync.ts discover chatgpt --profile zahary
```

This finds all thread URLs and creates stub files in `new/`.

#### Download threads

Download all queued threads (single worker):

```bash
npx tsx scripts/chat-sync.ts download chatgpt
```

Download with parallel workers:

```bash
# 4 workers
npx tsx scripts/chat-sync.ts download chatgpt --workers 4

# 8 workers
npx tsx scripts/chat-sync.ts download chatgpt --workers 8
```

Each worker:

- Claims threads atomically from `new/` → `tmp/`
- Extracts messages, canvas, research, attachments
- Completes download `tmp/` → `cur/`
- On failure, returns thread to queue `tmp/` → `new/`

#### One-step sync

Discover + download in one command:

```bash
# Single worker
npx tsx scripts/chat-sync.ts sync gemini --profile zahary

# Parallel workers
npx tsx scripts/chat-sync.ts sync claude --workers 4
```

## Architecture Overview

### Core Modules

- **thread-extractor.ts**: Single source of truth for all content extraction
- **browser-launcher.ts**: Centralized browser launching with profile support
- **cli-utils.ts**: Shared CLI argument parsing utilities
- **chat-maildir.ts**: Maildir queue operations
- **download-worker.ts**: Parallel worker implementation

### Service Adapters

Each service has an adapter that implements `IChatServiceAdapter`:

- `extractors/chatgpt-adapter.ts`: ChatGPT extraction logic
- `extractors/claude-adapter.ts`: Claude extraction logic
- `extractors/gemini-adapter.ts`: Gemini extraction logic
- `extractors/grok-adapter.ts`: Grok extraction logic
- `extractors/deepseek-adapter.ts`: DeepSeek extraction logic
- `extractors/kimi-adapter.ts`: Kimi extraction logic
- `extractors/chatzai-adapter.ts`: ChatZAI extraction logic

### Content Extractors

Specialized extractors for different content types:

- **canvas-extractor.ts**: Extracts canvas documents (ChatGPT Canvas, Claude Artifacts)
- **research-extractor.ts**: Extracts research documents (Deep Research)
- **file-downloader.ts**: Downloads file attachments

### Data Flow

```
┌─────────────────────┐
│  User Command       │
│  (test-single-      │
│   thread.ts or      │
│   chat-sync.ts)     │
└──────────┬──────────┘
           │
           ▼
┌─────────────────────┐
│  thread-extractor   │ ◄──── Single source of truth
│  extractThread()    │
└──────────┬──────────┘
           │
           ├─────► Service Adapter (chatgpt, claude, etc.)
           │       │
           │       ├─► loadAndExtractMessages()
           │       ├─► extractCanvas() (if supported)
           │       ├─► extractResearchDocument() (if supported)
           │       └─► extractAttachments() (if supported)
           │
           ├─────► CanvasExtractor.saveCanvas()
           ├─────► ResearchExtractor.saveResearchDocument()
           └─────► FileDownloader.downloadAttachment()
                   │
                   ▼
           ┌─────────────────┐
           │  ThreadExport    │
           │  - metadata      │
           │  - messages      │
           │  - canvas docs   │
           │  - research docs │
           │  - attachments   │
           └─────────────────┘
```

## Advanced Usage

### Custom Output Directory

```bash
npx tsx scripts/test-single-thread.ts chatgpt <url> --output ./my-exports
```

### Disable Specific Content Types

```bash
# Skip canvas extraction
npx tsx scripts/test-single-thread.ts chatgpt <url> --no-canvas

# Skip research documents
npx tsx scripts/test-single-thread.ts chatgpt <url> --no-research

# Skip attachments
npx tsx scripts/test-single-thread.ts chatgpt <url> --no-attachments

# Only extract messages
npx tsx scripts/test-single-thread.ts chatgpt <url> --no-canvas --no-research --no-attachments
```

### Environment Variables

- `AGENT_BROWSER_PROFILE`: Default profile name (default: "default")
- `PLAYWRIGHT_CHROMIUM_EXECUTABLE`: Path to Chromium browser (set by Nix flake)

## Troubleshooting

### Browser profile not found

```bash
# List available profiles
ls ~/Library/Application\ Support/agent-profiles/  # macOS
ls ~/.local/share/agent-profiles/                   # Linux

# Create new profile
just launch-browser-profile zahary
```

### Authentication required

If extraction fails with authentication errors:

1. Launch browser with your profile: `just launch-browser-profile zahary`
2. Log in to the service
3. Close the browser
4. Try extraction again

### Canvas/Research not extracted

Some services don't support all content types. Check the [Supported Services](#supported-services) table.

### Download hangs

If downloads hang:

1. Check browser profile is logged in: `just launch-browser-profile zahary`
2. Try visible mode: `npx tsx scripts/test-single-thread.ts chatgpt <url> --visible`
3. Check network connectivity
4. Verify URL is valid

### Worker coordination issues

If parallel workers conflict:

1. Reduce worker count: `--workers 2`
2. Check filesystem supports atomic renames (required for maildir)
3. Verify no other processes are modifying the maildir

## Development

### Adding a New Service

1. Create adapter in `extractors/{service}-adapter.ts`:

```typescript
import type { IChatServiceAdapter, ChatMetadata, ChatMessage } from '../chat-export-interfaces.js';

export class MyServiceAdapter implements IChatServiceAdapter {
  config = {
    name: 'MyService',
    chatUrlPattern: /myservice\.com\/chat\/([a-zA-Z0-9-]+)/,
  };

  async loadAndExtractMessages(page: Page, metadata: ChatMetadata): Promise<ChatMessage[]> {
    // Service-specific message extraction
  }

  // Optional: Implement extractCanvas(), extractResearchDocument(), extractAttachments()
}
```

2. Register adapter in `thread-extractor.ts`:

```typescript
const ADAPTERS: Record<string, IChatServiceAdapter> = {
  // ...
  myservice: new MyServiceAdapter(),
};
```

3. Add to worker registry in `download-worker.ts`:

```typescript
const adapters: Record<string, IChatServiceAdapter> = {
  // ...
  myservice: new MyServiceAdapter(),
};
```

4. Update CLI utils valid services list in `cli-utils.ts`:

```typescript
const validServices = [
  'chatgpt',
  'claude',
  'gemini',
  'grok',
  'deepseek',
  'kimi',
  'chatzai',
  'myservice',
];
```

### Testing

```bash
# Test single thread extraction
npx tsx scripts/test-single-thread.ts myservice <url>

# Test maildir workflow
npx tsx scripts/chat-sync.ts discover myservice
npx tsx scripts/chat-sync.ts download myservice --workers 1
```

## API Reference

### extractThread()

Main extraction function in `thread-extractor.ts`:

```typescript
export async function extractThread(
  service: string,
  chatUrl: string,
  options: ThreadExtractionOptions = {},
): Promise<ThreadExport>;
```

**Parameters**:

- `service`: Service name (chatgpt, claude, gemini, grok, deepseek, kimi, chatzai)
- `chatUrl`: Full URL to chat thread
- `options`: Extraction configuration
  - `profileName`: Browser profile (default: from AGENT_BROWSER_PROFILE or "default")
  - `headless`: Run headless (default: true)
  - `outputDir`: Base directory for exports (default: "./test-exports")
  - `extractCanvas`: Extract canvas documents (default: true)
  - `extractResearch`: Extract research documents (default: true)
  - `extractAttachments`: Download attachments (default: true)
  - `browserContext`: Reuse existing browser context (for workers)
  - `page`: Reuse existing page (for workers)

**Returns**: `ThreadExport` object with:

- `metadata`: Chat metadata (chatId, url, title, service, etc.)
- `messages`: Array of chat messages
- `canvasDocuments`: Array of canvas document metadata
- `researchDocuments`: Array of research document metadata
- `attachments`: Array of attachment metadata

### BrowserLauncher.launch()

Centralized browser launching in `browser-launcher.ts`:

```typescript
export class BrowserLauncher {
  static async launch(options: BrowserLaunchOptions = {}): Promise<BrowserContext>;
}
```

**Parameters**:

- `options.profileName`: Profile name (default: from AGENT_BROWSER_PROFILE or "default")
- `options.headless`: Run headless (default: true)
- `options.viewport`: Viewport size (default: { width: 1280, height: 720 })
- `options.timeout`: Launch timeout in ms (default: 60000)

**Returns**: Playwright `BrowserContext`

### CliUtils

Shared CLI argument parsing in `cli-utils.ts`:

```typescript
export class CliUtils {
  static getArg(name: string, argv?: string[]): string | undefined;
  static hasArg(name: string, argv?: string[]): boolean;
  static getProfile(argv?: string[]): string;
  static getService(argv?: string[]): string | undefined;
  static getChatUrl(argv?: string[]): string | undefined;
  static remaining(argv?: string[]): string[];
}
```

## License

This project is licensed under the **AGPL-3.0-only** license.
