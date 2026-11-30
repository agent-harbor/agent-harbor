# Deep Research Document Extraction - Implementation Summary

**Status**: Implemented; not yet validated against live ChatGPT or Gemini research chats
**Date**: 2026-02-03
**Author**: Claude Code

## Overview

This document describes the implementation of deep research document extraction for ChatGPT and Gemini services. Deep research documents are comprehensive, long-form AI-generated reports (5000+ characters) with structured sections, citations, and optionally export buttons for PDF/DOCX downloads.

## Architecture

### Storage Structure (Maildir)

```
chat-exports/
└── {service}/
    └── cur/
        └── research/
            └── {chatid}/
                ├── research-001.md   # Markdown extraction (primary)
                ├── research-001.pdf  # Optional PDF export
                ├── research-001.docx # Optional DOCX export
                └── research-002.md   # Version 2 (updates)
```

### Type Definitions

**File**: `scripts/chat-export-interfaces.ts`

```typescript
interface ResearchDocumentMetadata {
  id: string; // Unique identifier
  title: string; // Document title
  content: string; // Full markdown content
  sections?: Array<{
    // Structured sections
    heading: string;
    content: string;
    level: number; // 1-6 for h1-h6
  }>;
  sources?: SourceReference[]; // Citations/sources
  generatedAt?: string; // ISO timestamp
  format?: 'markdown' | 'html' | 'pdf' | 'docx';
  wordCount?: number;
  plan?: string; // Research plan/outline
  queries?: string[]; // Search queries used
  exportFormats?: Array<'pdf' | 'docx'>; // Available exports (Gemini)
}

interface ResearchDocumentReference {
  id: string;
  path: string; // Relative path to document
  title: string;
  formats?: Array<{
    // Multiple format support
    format: 'markdown' | 'html' | 'pdf' | 'docx';
    path: string;
    size?: number;
  }>;
}
```

## Implementation Details

### 1. ChatGPT Adapter (`scripts/extractors/chatgpt-adapter.ts`)

**Detection Logic**:

- Text length > 5000 characters
- Contains h1 title element
- Contains 2+ h2 section headings

**Extraction Process**:

1. Extract title from h1 element
2. Walk DOM tree between headings to extract sections
3. Extract sources from links
4. Extract search queries (if visible)
5. Extract research plan from "Plan/Outline/Approach" sections
6. Convert to markdown format
7. Calculate word count

**Features**:

- ✅ DOM-based extraction (no export buttons in ChatGPT)
- ✅ Hierarchical section parsing (h1-h6)
- ✅ Source citation extraction
- ✅ Research plan detection
- ✅ Search query extraction

### 2. Gemini Adapter (`scripts/extractors/gemini-adapter.ts`)

**Detection Logic**: Same as ChatGPT

**Additional Features**:

- ✅ Export button detection (PDF/DOCX)
- ✅ Populates `exportFormats` field
- ✅ Hybrid approach: DOM extraction + optional downloads

**Export Button Patterns**:

```typescript
// PDF buttons
'button:has-text("PDF")';
'button:has-text("Export PDF")';
'a:has-text("PDF")';

// DOCX buttons
'button:has-text("DOCX")';
'button:has-text("Word")';
'a:has-text("Export DOCX")';
```

### 3. Research Extractor (`scripts/research-extractor.ts`)

**Core Utilities**:

```typescript
class ResearchExtractor {
  // File operations
  static generateFilename(index: number, format: string): string
  static saveResearchDocument(...): Promise<string>
  static getNextIndex(...): Promise<number>
  static listResearchDocuments(...): Promise<string[]>

  // Export button handling
  static downloadViaExportButton(...): Promise<string | undefined>
  static findExportButton(...): Promise<Locator | undefined>

  // Version tracking
  static checkExistingVersion(...): Promise<{exists: boolean; version: number}>
  static saveResearchDocumentVersioned(...): Promise<{filepath: string; version: number}>

  // Cross-referencing
  static processCrossReferences(metadata): ResearchDocumentMetadata
}
```

**Numbering**: the sync numbers a chat's research documents by their order
among its messages and writes them again on every sync, so a resync replaces
`research-001.md` rather than adding a version. `checkExistingVersion` and
`saveResearchDocumentVersioned` (title-based versions) are not used by the
sync.

**Cross-Referencing**:

- Converts numbered citations `[1]` to hyperlinks
- Converts named citations `[Source Name]` to hyperlinks
- Creates citation index mapping numbers to sources
- Example:

  ```markdown
  # Before

  According to recent studies [1], the technology...

  # After

  According to recent studies [1](https://example.com 'Study Title'), the technology...
  ```

### 4. Main Integration (`scripts/thread-extractor.ts`)

`extractThread()` pairs the exported messages with the service's message
elements by position (the `i`-th message with the `i`-th element, up to the
shorter list) and, for each assistant message, calls
`adapter.extractResearchDocument(page, messageElement, chatId)`. Each
research document found is saved under the next number in that chat's run
and referenced from its message:

```typescript
const research = await adapter.extractResearchDocument(page, messageElement, chatId);
if (research) {
  allResearch.push(research);
  const researchIndex = allResearch.length;
  await ResearchExtractor.saveResearchDocument(research, chatId, service, outputDir, researchIndex);
  message.research = ResearchExtractor.toReference(research, chatId, service, researchIndex);
}
```

### 5. Worker Integration (`scripts/download-worker.ts`)

**Changes**:

- Added `exportsBase` parameter to `downloadChat()` function
- Same extraction logic as main workflow
- Supports parallel downloads with proper directory handling

## Features Implemented

### ✅ Core Features

- [x] ChatGPT deep research extraction via DOM
- [x] Gemini deep research extraction via DOM
- [x] Markdown format generation
- [x] Structured section parsing (h1-h6)
- [x] Source citation extraction
- [x] Search query extraction
- [x] Word count calculation
- [x] Research plan extraction
- [x] Cross-reference processing
- [x] Export button detection (Gemini)
- [x] Export button download infrastructure

### ✅ Integration

- [x] chat-sync.ts main workflow
- [x] download-worker.ts parallel downloads
- [x] Maildir storage architecture
- [x] Message metadata linking
- [x] TypeScript type safety

### ⏳ Pending (Requires Dependencies)

- [ ] PDF to Markdown conversion (needs `pdf-parse`)
- [ ] DOCX to Markdown conversion (needs `mammoth`)

## Usage

### Manual Testing

Test with a specific ChatGPT deep research chat:

```bash
npx tsx scripts/test-deep-research.ts https://chatgpt.com/c/6980d6f1-6254-832a-a076-820b442389a4
```

### Production Use

Research extraction is automatically integrated into the chat export workflow:

```bash
# Discover chats
npx tsx scripts/chat-sync.ts discover chatgpt

# Download chats (includes research extraction)
npx tsx scripts/chat-sync.ts download chatgpt

# Parallel download with workers
npx tsx scripts/chat-sync.ts download chatgpt --workers 4
```

Research documents are saved alongside chat exports:

- Chat: `chat-exports/chatgpt/cur/{chatid}.json`
- Research: `chat-exports/chatgpt/cur/research/{chatid}/research-001.md`

## Detection Criteria

A message is identified as a deep research document if ALL conditions are met:

1. **Length**: Text content > 5000 characters
2. **Title**: Contains exactly one h1 element
3. **Structure**: Contains 2+ h2 section headings
4. **Role**: Message is from assistant (not user)

## Export Formats

### Markdown (Primary)

- Always extracted via DOM
- Includes title, sections, sources
- Cross-referenced citations
- Version metadata

### PDF/DOCX (Optional - Gemini)

- Detected via export buttons
- Downloaded using Playwright's download API
- Saved alongside markdown version
- Multiple formats tracked in `ResearchDocumentReference.formats[]`

## File Naming Convention

```
research-{index}.{ext}
```

Examples:

- `research-001.md` - First research doc (markdown)
- `research-001.pdf` - First research doc (PDF export)
- `research-002.md` - Second research doc in the chat

## Code Quality

### Error Handling

- Graceful degradation: extraction failures don't block chat downloads. Each failure is recorded
  in the export's `metadata.incompleteArtifacts`, and the next sync re-downloads the chat to retry
  it ([Incremental-Sync-Guide.md § Change Detection](Incremental-Sync-Guide.md#change-detection))
- Comprehensive try-catch blocks
- Logging for debugging
- Continues processing other messages on error

### Performance

- Lazy evaluation: only processes assistant messages
- Efficient DOM traversal
- Parallel processing in worker threads
- Atomic file operations

### Testing

- Type-checked with TypeScript (no compilation errors)
- Follows existing codebase patterns
- Reuses proven utilities (FileDownloader, Maildir)
- Comprehensive logging for debugging

## Known Limitations

### Test Script Issue (RESOLVED)

~~The standalone test script (`test-deep-research.ts`) encounters a Playwright browser version mismatch.~~

**Status**: ✅ Fixed in commit adding playwright 1.57.0 to root package.json

**Solution**: Added playwright@1.57.0 as a direct dependency in:

- Root `package.json` (for scripts/ directory)
- `webui/app/package.json` (to override @storybook/test-runner's playwright dependency)
- Updated `scripts/sync-playwright-versions.sh` to check all three locations

The test script now launches successfully with the Nix-provided chromium browser.

### PDF/DOCX Conversion

- **Status**: Infrastructure implemented but conversion not enabled
- **Reason**: Requires external dependencies (`mammoth`, `pdf-parse`)
- **Next Steps**:
  1. Add to package.json: `yarn add mammoth pdf-parse`
  2. Implement conversion in ResearchExtractor
  3. Test with actual files

## References

- [ChatGPT Deep Research](https://openai.com/index/introducing-chatgpt-pro/)
- [Gemini Deep Research](https://blog.google/products/gemini/google-gemini-deep-research/)
- [Playwright Downloads API](https://playwright.dev/docs/downloads)
- [Maildir Specification](https://cr.yp.to/proto/maildir.html)

## Next Steps

1. **Production Testing**
   - Test with real ChatGPT deep research chats
   - Test with Gemini deep research (verify export buttons)
   - Validate markdown quality

2. **Document Conversion** (Optional)

   ```bash
   yarn add mammoth pdf-parse @types/pdf-parse
   ```

   Then implement conversion methods in ResearchExtractor

3. **User Configuration** (Optional)
   - Add preferences for auto-downloading PDF/DOCX
   - Format selection (markdown only vs all formats)

4. **Enhancements** (Future)
   - Incremental updates (detect changed sections only)
   - Research diff visualization
   - Citation graph analysis
   - Export to other formats (HTML, LaTeX, etc.)

## Summary

The deep research extraction is implemented for ChatGPT and Gemini and integrated into the sync, and it has been type-checked only: it is not production-ready until the production testing under Next Steps has passed. PDF/DOCX conversion requires adding external dependencies but the infrastructure is in place.
