#!/usr/bin/env npx tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Thread Extractor - Unified Thread Extraction
 *
 * Single source of truth for extracting ALL content from a chat thread:
 * - Messages (chat history)
 * - Canvas documents (ChatGPT Canvas, Claude Artifacts)
 * - Research documents (ChatGPT Deep Research, Gemini Deep Research)
 * - File attachments (images, PDFs, etc.)
 *
 * This module eliminates code duplication by providing a unified extraction
 * interface used by:
 * - Maildir workflow (chat-sync.ts, download-worker.ts)
 * - Standalone scripts (test-single-thread.ts)
 * - Integration tests
 *
 * Key Features:
 * - Automatic canvas extraction (HIGHEST PRIORITY - was missing!)
 * - Research document extraction
 * - File attachment downloading
 * - Browser context reuse for efficiency
 * - Configurable content types (enable/disable specific extractions)
 *
 * Usage:
 *   import { extractThread } from './thread-extractor.js';
 *
 *   const result = await extractThread('chatgpt', chatUrl, {
 *     profileName: 'zahary',
 *     headless: true,
 *     extractCanvas: true,
 *     extractResearch: true,
 *     extractAttachments: true,
 *   });
 *
 * References:
 * - Canvas extraction: scripts/canvas-extractor.ts
 * - Research extraction: scripts/research-extractor.ts
 * - Service adapters: scripts/extractors/
 */

import type { Page, BrowserContext } from 'playwright';
import type {
  ChatMetadata,
  ChatMessage,
  CanvasMetadata,
  ResearchDocumentMetadata,
  AttachmentMetadata,
  IChatServiceAdapter,
} from './chat-export-interfaces.js';
import { BrowserLauncher } from './browser-launcher.js';
import { CanvasExtractor } from './canvas-extractor.js';
import { ResearchExtractor } from './research-extractor.js';
import { FileDownloader } from './file-downloader.js';

// Import service adapters
import { ChatGPTAdapter } from './extractors/chatgpt-adapter.js';
import { ClaudeAdapter } from './extractors/claude-adapter.js';
import { GeminiAdapter } from './extractors/gemini-adapter.js';
import { GrokAdapter } from './extractors/grok-adapter.js';
import { DeepSeekAdapter } from './extractors/deepseek-adapter.js';
import { KimiAdapter } from './extractors/kimi-adapter.js';
import { ChatZAIAdapter } from './extractors/chatzai-adapter.js';

/**
 * Options for thread extraction
 */
export interface ThreadExtractionOptions {
  /** Profile name to use (default: from AGENT_BROWSER_PROFILE or "default") */
  profileName?: string;

  /** Run headless (default: true) */
  headless?: boolean;

  /** Base directory for exports (default: "./test-exports") */
  outputDir?: string;

  /** Extract canvas documents (default: true) */
  extractCanvas?: boolean;

  /** Extract research documents (default: true) */
  extractResearch?: boolean;

  /** Download attachments (default: true) */
  extractAttachments?: boolean;

  /** Reuse existing browser context (for workers) */
  browserContext?: BrowserContext;

  /** Reuse existing page (for workers) */
  page?: Page;
}

/**
 * Result of thread extraction
 * Contains all extracted content with metadata
 */
export interface ThreadExport {
  metadata: ChatMetadata;
  messages: ChatMessage[];
  canvasDocuments: CanvasMetadata[];
  researchDocuments: ResearchDocumentMetadata[];
  attachments: AttachmentMetadata[];
}

/**
 * Service adapter registry
 * Maps service names to adapter instances
 */
const ADAPTERS: Record<string, IChatServiceAdapter> = {
  chatgpt: new ChatGPTAdapter(),
  claude: new ClaudeAdapter(),
  gemini: new GeminiAdapter(),
  grok: new GrokAdapter(),
  deepseek: new DeepSeekAdapter(),
  kimi: new KimiAdapter(),
  chatzai: new ChatZAIAdapter(),
};

/**
 * Get service adapter for a given service name
 *
 * @param service - Service name (chatgpt, claude, gemini, grok, deepseek)
 * @returns Service adapter instance
 * @throws Error if service is not supported
 */
function getAdapter(service: string): IChatServiceAdapter {
  const adapter = ADAPTERS[service.toLowerCase()];
  if (!adapter) {
    const supportedServices = Object.keys(ADAPTERS).join(', ');
    throw new Error(`Unsupported service: ${service}. Supported services: ${supportedServices}`);
  }
  return adapter;
}

/**
 * Extract metadata from chat URL
 *
 * @param service - Service name
 * @param chatUrl - Chat URL
 * @returns Basic chat metadata
 */
function extractMetadata(service: string, chatUrl: string): ChatMetadata {
  const adapter = getAdapter(service);

  // Extract chat ID from URL
  const match = chatUrl.match(adapter.config.chatUrlPattern);
  if (!match) {
    throw new Error(
      `Failed to extract chat ID from URL: ${chatUrl} using pattern: ${adapter.config.chatUrlPattern}`,
    );
  }

  const chatId = match[1];

  return {
    chatId,
    url: chatUrl,
    title: 'Unknown', // Will be updated after extraction
    service: adapter.config.name,
    discoveredAt: new Date().toISOString(),
  };
}

/**
 * Extract all content from a chat thread
 *
 * This is the core extraction function that:
 * 1. Navigates to the chat URL
 * 2. Extracts all messages
 * 3. For each assistant message:
 *    - Extracts canvas documents (if enabled and adapter supports it)
 *    - Extracts research documents (if enabled and adapter supports it)
 *    - Downloads attachments (if enabled and adapter supports it)
 * 4. Saves all content to disk
 * 5. Returns complete ThreadExport with all metadata
 *
 * @param service - Service name (chatgpt, claude, gemini, grok, deepseek)
 * @param chatUrl - Chat URL to extract
 * @param options - Extraction options
 * @returns ThreadExport with all extracted content
 */
export async function extractThread(
  service: string,
  chatUrl: string,
  options: ThreadExtractionOptions = {},
): Promise<ThreadExport> {
  // Get adapter
  const adapter = getAdapter(service);
  console.log(`[thread-extractor] Extracting thread from ${adapter.config.name}: ${chatUrl}`);

  // Set defaults
  const outputDir = options.outputDir || './test-exports';
  const extractCanvas = options.extractCanvas !== false; // Default: true
  const extractResearch = options.extractResearch !== false; // Default: true
  const extractAttachments = options.extractAttachments !== false; // Default: true

  // Get or create browser context
  const contextOwned = !options.browserContext;
  const context =
    options.browserContext ||
    (await BrowserLauncher.launch({
      profileName: options.profileName,
      headless: options.headless ?? true,
    }));

  // Get or create page
  const pageOwned = !options.page;
  const page = options.page || context.pages()[0] || (await context.newPage());

  try {
    // Navigate to chat URL
    console.log(`[thread-extractor] Navigating to: ${chatUrl}`);
    await page.goto(chatUrl, { timeout: 60000, waitUntil: 'domcontentloaded' });

    // Extract basic metadata from URL
    const metadata = extractMetadata(service, chatUrl);

    // Extract messages
    console.log(`[thread-extractor] Extracting messages...`);
    const messages = await adapter.loadAndExtractMessages(page, metadata);
    console.log(`[thread-extractor] Extracted ${messages.length} messages`);

    // Update metadata with message count
    metadata.messageCount = messages.length;

    // Try to extract title from first message or page
    if (messages.length > 0) {
      const firstUserMessage = messages.find(m => m.role === 'user');
      if (firstUserMessage && firstUserMessage.content) {
        // Use first line of first user message as title
        metadata.title = firstUserMessage.content.split('\n')[0].slice(0, 100);
      }
    }

    // Arrays to collect extracted content
    const allCanvas: CanvasMetadata[] = [];
    const allResearch: ResearchDocumentMetadata[] = [];
    const allAttachments: AttachmentMetadata[] = [];

    // Process each message for additional content
    // We need to re-locate message elements in the DOM to extract canvas/research/attachments
    console.log('[thread-extractor] Processing messages for canvas, research, and attachments...');

    // Re-locate message elements
    // Different services use different selectors for messages
    let messageSelector = '[data-message-author-role]'; // Default for ChatGPT
    if (service.toLowerCase() === 'gemini') {
      messageSelector = 'user-query, model-response';
    } else if (service.toLowerCase() === 'claude') {
      messageSelector = 'article[role="presentation"]';
    } else if (service.toLowerCase() === 'grok') {
      messageSelector = '.message'; // Approximate selector
    }

    const messageElements = await page.locator(messageSelector).all();

    // Process each message with its corresponding DOM element
    for (let i = 0; i < Math.min(messages.length, messageElements.length); i++) {
      const message = messages[i];
      const messageElement = messageElements[i];

      // Skip user messages (they don't have canvas/research)
      if (message.role !== 'assistant') {
        continue;
      }

      // Extract canvas documents (if adapter supports it and enabled)
      if (extractCanvas && adapter.extractCanvas) {
        try {
          const canvases = await adapter.extractCanvas(page, messageElement, metadata.chatId);
          if (canvases.length > 0) {
            console.log(`  Message ${i + 1}: Found ${canvases.length} canvas document(s)`);
            allCanvas.push(...canvases);

            // Save canvas documents to disk
            for (let j = 0; j < canvases.length; j++) {
              const canvasIndex = allCanvas.length - canvases.length + j + 1;
              const relativePath = CanvasExtractor.saveCanvas(
                outputDir,
                service.toLowerCase(),
                metadata.chatId,
                canvases[j],
                canvasIndex,
              );

              // Add canvas reference to message
              message.canvas = CanvasExtractor.toReference(
                canvases[j],
                metadata.chatId,
                canvasIndex,
              );
              console.log(`    Saved canvas: ${relativePath}`);
            }
          }
        } catch (error) {
          console.error(`  Message ${i + 1}: Failed to extract canvas:`, error);
        }
      }

      // Extract research documents (if adapter supports it and enabled)
      if (extractResearch && adapter.extractResearchDocument) {
        try {
          const research = await adapter.extractResearchDocument(
            page,
            messageElement,
            metadata.chatId,
          );
          if (research) {
            console.log(`  Message ${i + 1}: Found research document: ${research.title}`);
            allResearch.push(research);

            // Save research document to disk
            const researchIndex = allResearch.length;
            const savedPath = await ResearchExtractor.saveResearchDocument(
              research,
              metadata.chatId,
              service.toLowerCase(),
              outputDir,
              researchIndex,
            );

            // Add research reference to message
            message.research = ResearchExtractor.toReference(
              research,
              metadata.chatId,
              service.toLowerCase(),
              researchIndex,
            );
            console.log(`    Saved research: ${savedPath}`);
          }
        } catch (error) {
          console.error(`  Message ${i + 1}: Failed to extract research:`, error);
        }
      }

      // Extract and download attachments (if adapter supports it and enabled)
      if (extractAttachments && adapter.extractAttachments) {
        try {
          const attachmentInfos = await adapter.extractAttachments(
            page,
            messageElement,
            metadata.chatId,
          );
          if (attachmentInfos.length > 0) {
            console.log(`  Message ${i + 1}: Found ${attachmentInfos.length} attachment(s)`);

            // Create downloader instance
            const downloader = new FileDownloader(page);

            // Download directory
            const attachmentsDir = `${outputDir}/${service.toLowerCase()}/cur/attachments/${metadata.chatId}`;

            // Download each attachment
            const downloadedAttachments: AttachmentMetadata[] = [];
            for (const attachmentInfo of attachmentInfos) {
              try {
                const downloadedMetadata = await downloader.downloadAttachment(
                  attachmentInfo.url,
                  attachmentsDir,
                  attachmentInfo.filename,
                );
                downloadedAttachments.push(downloadedMetadata);
                console.log(`    Downloaded: ${downloadedMetadata.filename}`);
              } catch (error) {
                console.error(`    Failed to download ${attachmentInfo.filename}: ${error}`);
                // Store metadata even if download failed
                downloadedAttachments.push(attachmentInfo);
              }
            }

            // Add attachments to message and collection
            message.attachments = downloadedAttachments;
            allAttachments.push(...downloadedAttachments);
          }
        } catch (error) {
          console.error(`  Message ${i + 1}: Failed to extract attachments:`, error);
        }
      }
    }

    console.log('[thread-extractor] Extraction complete!');
    console.log(`  Messages: ${messages.length}`);
    console.log(`  Canvas documents: ${allCanvas.length}`);
    console.log(`  Research documents: ${allResearch.length}`);
    console.log(`  Attachments: ${allAttachments.length}`);

    // Return complete export
    return {
      metadata,
      messages,
      canvasDocuments: allCanvas,
      researchDocuments: allResearch,
      attachments: allAttachments,
    };
  } finally {
    // Clean up if we own the page/context
    if (pageOwned && !options.page) {
      await page.close();
    }
    if (contextOwned && !options.browserContext) {
      await context.close();
    }
  }
}
