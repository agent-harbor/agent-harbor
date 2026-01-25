/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Grok Service Adapter
 *
 * Implements chat discovery and message extraction for Grok.
 */

import type { Page, Locator } from 'playwright';
import type {
  IChatServiceAdapter,
  ServiceConfig,
  ChatMetadata,
  ChatMessage,
  AttachmentMetadata,
  CanvasMetadata,
  MessageMetadata,
} from '../chat-export-interfaces';
import {
  extractThinking,
  extractSources,
  extractSearchQueries,
  extractToolInvocations,
  extractInlineCitations,
} from '../metadata-extractor';

export class GrokAdapter implements IChatServiceAdapter {
  readonly config: ServiceConfig = {
    name: 'Grok',
    url: 'https://grok.com',
    chatLinkSelector: 'a[href^="/c/"]',
    chatUrlPattern: /\/c\/([a-zA-Z0-9-]+)/,
    messageContainerSelector: 'button[aria-label="Edit"], button[aria-label="Like"]',
    userMessageIndicator: 'button[aria-label="Edit"]',
    assistantMessageIndicator: 'button[aria-label="Like"]',
    titleSelector: 'h1',
    hasCommandMenu: true,
  };

  /**
   * Handle infinite scroll in Grok's "See all" dialog
   */
  async handleInfiniteScroll(page: Page): Promise<number> {
    try {
      console.log('  Clicking "See all" to open full history...');
      // There are multiple "See all" buttons, get the one in the History section
      const seeAllButtons = page.locator('button:has-text("See all")');
      const count = await seeAllButtons.count();
      // The History "See all" button is typically the second one (index 1)
      if (count >= 2) {
        await seeAllButtons.nth(1).click();
      } else if (count === 1) {
        await seeAllButtons.first().click();
      }
      await page.waitForTimeout(2000);
      console.log('  Command menu opened');

      // Scroll the command menu dialog to load all chats (lazy loading)
      console.log('  Loading full chat history via infinite scroll in command menu...');
      const scrollResult = (await page.evaluate(`
        (async () => {
          const dialog = document.querySelector('[role="dialog"]');
          if (!dialog) return { error: 'No dialog found' };

          // Find scrollable element within the dialog
          const allElements = dialog.querySelectorAll('*');
          let scrollableElement = null;

          for (const el of allElements) {
            const style = window.getComputedStyle(el);
            if (style.overflowY === 'auto' || style.overflowY === 'scroll') {
              if (el.scrollHeight > el.clientHeight) {
                scrollableElement = el;
                break;
              }
            }
          }

          if (!scrollableElement) return { error: 'No scrollable element found' };

          // Scroll in steps to trigger lazy loading
          let previousHeight = scrollableElement.scrollHeight;
          let stableCount = 0;
          let iterations = 0;
          const maxIterations = 30;

          while (iterations < maxIterations) {
            scrollableElement.scrollTop = scrollableElement.scrollHeight;
            await new Promise(resolve => setTimeout(resolve, 1000));

            const currentHeight = scrollableElement.scrollHeight;

            if (currentHeight === previousHeight) {
              stableCount++;
              if (stableCount >= 3) {
                break;
              }
            } else {
              stableCount = 0;
            }

            previousHeight = currentHeight;
            iterations++;
          }

          const finalLinks = dialog.querySelectorAll('a[href^="/c/"]').length;
          return { success: true, finalLinks, iterations };
        })()
      `)) as { success?: boolean; finalLinks?: number; iterations?: number; error?: string };

      if (scrollResult.error) {
        console.log(`  Scroll error: ${scrollResult.error}`);
        return 0;
      } else if (scrollResult.success) {
        console.log(
          `  Loaded ${scrollResult.finalLinks} chats after ${scrollResult.iterations} scroll iterations`,
        );
        return scrollResult.finalLinks || 0;
      }

      return 0;
    } catch (error) {
      console.log(`  Failed to open/scroll command menu: ${error}`);
      return 0;
    }
  }

  /**
   * List all chats from Grok
   */
  async listChats(page: Page): Promise<ChatMetadata[]> {
    console.log(`Navigating to ${this.config.url}...`);
    await page.goto(this.config.url, { waitUntil: 'networkidle', timeout: 60000 });
    await page.waitForTimeout(2000);

    // Handle infinite scroll in command menu
    await this.handleInfiniteScroll(page);

    // Extract chat links
    console.log('Extracting chat links...');
    const links = await page.locator(this.config.chatLinkSelector).all();

    const chats: ChatMetadata[] = [];

    for (const link of links) {
      try {
        const href = await link.getAttribute('href');
        if (!href) continue;

        const fullUrl = href.startsWith('http') ? href : new URL(href, this.config.url).toString();
        const match = fullUrl.match(this.config.chatUrlPattern);
        if (!match) continue;

        const chatId = match[1];
        const titleText = await link.textContent();
        const title = titleText?.trim() || 'Untitled';

        chats.push({
          chatId,
          url: fullUrl,
          title,
          service: this.config.name,
          discoveredAt: new Date().toISOString(),
        });
      } catch {
        // Skip invalid links
      }
    }

    return chats;
  }

  /**
   * Extract messages from a Grok chat
   *
   * Grok uses Edit buttons for user messages and Like buttons for assistant messages
   */
  async extractMessages(page: Page, _metadata: ChatMetadata): Promise<ChatMessage[]> {
    // Use page.evaluate to extract messages in browser context
    const messagesData = (await page.evaluate(`
      (() => {
        const messages = [];

        // Find all buttons
        const allButtons = document.querySelectorAll('button');
        const editButtons = [];
        const likeButtons = [];

        allButtons.forEach(btn => {
          const ariaLabel = btn.getAttribute('aria-label');
          if (ariaLabel === 'Edit') editButtons.push(btn);
          if (ariaLabel === 'Like') likeButtons.push(btn);
        });

        // Find user messages by Edit button proximity
        editButtons.forEach((btn) => {
          let container = btn.parentElement;
          let attempts = 0;
          while (container && attempts < 10) {
            const paragraphs = container.querySelectorAll('p');
            // Filter out paragraphs inside buttons
            const validPs = Array.from(paragraphs).filter(p => !p.closest('button'));
            if (validPs.length > 0) {
              const texts = validPs.map(p => p.textContent?.trim()).filter(Boolean);
              // Filter out the "How can Grok help?" prompt
              if (texts.length > 0 && texts[0] !== 'How can Grok help?') {
                messages.push({
                  role: 'user',
                  content: texts.join('\\n\\n'),
                  index: messages.length
                });
                break;
              }
            }
            container = container.parentElement;
            attempts++;
          }
        });

        // Find assistant messages by Like button proximity
        likeButtons.forEach((btn) => {
          let container = btn.parentElement;
          let attempts = 0;
          while (container && attempts < 10) {
            const paragraphs = container.querySelectorAll('p');
            // Filter out paragraphs inside buttons
            const validPs = Array.from(paragraphs).filter(p => !p.closest('button'));
            if (validPs.length > 0) {
              const texts = validPs.map(p => p.textContent?.trim()).filter(Boolean);
              // Filter out the "How can Grok help?" prompt
              if (texts.length > 0 && texts[0] !== 'How can Grok help?') {
                messages.push({
                  role: 'assistant',
                  content: texts.join('\\n\\n'),
                  index: messages.length
                });
                break;
              }
            }
            container = container.parentElement;
            attempts++;
          }
        });

        // Sort by index to maintain conversation order
        return messages.sort((a, b) => a.index - b.index);
      })()
    `)) as Array<{ index: number; role: 'user' | 'assistant'; content: string }>;

    console.log(`  Found ${messagesData.length} messages via button proximity detection`);

    // Convert to ChatMessage format (without index)
    return messagesData.map(({ role, content }) => ({ role, content }));
  }

  /**
   * Scroll through chat to load all messages (handles lazy loading)
   * Scrolls to top first to load oldest messages, then scrolls down to ensure all are loaded
   */
  private async scrollChatToLoadAllMessages(page: Page): Promise<void> {
    console.log('  Scrolling to top of chat...');

    let previousHeight = 0;
    let stableIterations = 0;

    // Scroll up to load older messages
    for (let i = 0; i < 30; i++) {
      const scrollHeight = (await page.evaluate(`
        (() => {
          const main = document.querySelector('main') || document.body;
          main.scrollTop = 0;
          return main.scrollHeight;
        })()
      `)) as number;

      if (scrollHeight === previousHeight) {
        stableIterations++;
        if (stableIterations >= 3) {
          break;
        }
      } else {
        stableIterations = 0;
      }

      previousHeight = scrollHeight;
      await page.waitForTimeout(1000);
    }

    // Now scroll down to ensure all messages are loaded
    console.log('  Scrolling down through chat...');
    previousHeight = 0;
    stableIterations = 0;

    for (let i = 0; i < 50; i++) {
      const scrollHeight = (await page.evaluate(`
        (() => {
          const main = document.querySelector('main') || document.body;
          main.scrollTop = main.scrollHeight;
          return main.scrollHeight;
        })()
      `)) as number;

      if (scrollHeight === previousHeight) {
        stableIterations++;
        if (stableIterations >= 3) {
          break;
        }
      } else {
        stableIterations = 0;
      }

      previousHeight = scrollHeight;
      await page.waitForTimeout(1000);
    }

    // Final scroll to very top to reset view
    await page.evaluate(`
      (() => {
        const main = document.querySelector('main') || document.body;
        main.scrollTop = 0;
      })()
    `);
    await page.waitForTimeout(500);
  }

  /**
   * Load chat and extract all messages with proper scrolling support
   * This ensures all messages are loaded before extraction
   */
  async loadAndExtractMessages(page: Page, metadata: ChatMetadata): Promise<ChatMessage[]> {
    // Wait for initial hydration
    await page.waitForTimeout(2000);

    // Scroll through the chat to load all messages (handles lazy loading / infinite scroll)
    await this.scrollChatToLoadAllMessages(page);

    // Extract messages
    return await this.extractMessages(page, metadata);
  }

  /**
   * Extract file attachments from a message element
   *
   * Grok attachments can appear in several forms:
   * - Images embedded in message content
   * - Files shown with download links
   * - Uploaded file indicators
   *
   * This method extracts metadata without downloading the files.
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element (parent containing Edit/Like buttons)
   * @param chatId - Chat ID for organizing attachments
   * @returns Array of attachment metadata
   */
  async extractAttachments(
    page: Page,
    messageElement: Locator,
    _chatId: string,
  ): Promise<AttachmentMetadata[]> {
    const attachments: AttachmentMetadata[] = [];

    // Extract images from message
    // Grok renders images within message containers
    const images = await messageElement.locator('img[src]').all();
    for (const img of images) {
      try {
        const src = await img.getAttribute('src');
        if (!src) continue;

        // Skip data URLs and small UI icons
        if (src.startsWith('data:')) continue;
        if (src.includes('icon') || src.includes('avatar')) continue;

        // Extract filename from URL or generate one
        const urlObj = new URL(src, 'https://grok.com');
        let filename = urlObj.pathname.split('/').pop() || 'image.png';

        // Ensure filename has an extension
        if (!filename.includes('.')) {
          filename = `image-${Date.now()}.png`;
        }

        // Build relative path
        const relativePath = `attachments/${_chatId}/${filename}`;

        // Create metadata entry
        attachments.push({
          filename,
          path: relativePath,
          type: 'image/png', // Default, will be corrected during download
          size: 0, // Will be filled in during download
          url: src,
        });
      } catch (error) {
        // Skip invalid images
        console.error('Failed to extract image attachment:', error);
      }
    }

    // Extract file download links
    const fileLinks = await messageElement.locator('a[download], a[href*="/file/"]').all();
    for (const link of fileLinks) {
      try {
        const href = await link.getAttribute('href');
        if (!href) continue;

        // Get download attribute or filename from href
        const downloadAttr = await link.getAttribute('download');
        const filename = downloadAttr || href.split('/').pop() || 'file';

        // Build relative path
        const relativePath = `attachments/${_chatId}/${filename}`;

        // Create metadata entry
        attachments.push({
          filename,
          path: relativePath,
          type: 'application/octet-stream', // Will be corrected during download
          size: 0, // Will be filled in during download
          url: href,
        });
      } catch (error) {
        // Skip invalid links
        console.error('Failed to extract file attachment:', error);
      }
    }

    return attachments;
  }

  /**
   * Extract Canvas/Workspace documents from a message element
   *
   * Grok Canvas Detection Strategy:
   * - Research indicates Grok may have canvas or workspace features
   * - Look for code blocks, interactive elements, or document editors
   * - Check for embedded content or previews
   *
   * Note: As of the time of this implementation, Grok's canvas features
   * are not as well-documented as ChatGPT Canvas or Claude Artifacts.
   * This implementation provides a foundation that can be expanded as more
   * information becomes available.
   *
   * Detection approach:
   * 1. Check for code blocks that may represent canvas content
   * 2. Look for interactive widgets or embedded documents
   * 3. Extract substantial code content that seems like standalone documents
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element (container with Edit/Like buttons)
   * @param chatId - Chat ID for organizing canvas files
   * @returns Array of canvas metadata
   */
  async extractCanvas(
    page: Page,
    messageElement: Locator,
    _chatId: string,
  ): Promise<CanvasMetadata[]> {
    const canvases: CanvasMetadata[] = [];

    try {
      // Strategy 1: Look for code blocks
      // Grok may display code in <pre><code> blocks similar to other services
      const codeBlocks = await messageElement.locator('pre code').all();

      for (const codeBlock of codeBlocks) {
        try {
          const content = (await codeBlock.textContent()) || '';
          if (!content.trim()) continue;

          // Determine language/type from class attributes
          const className = (await codeBlock.getAttribute('class')) || '';
          let type = 'code';
          let language: string | undefined;

          // Parse language from class (e.g., "language-javascript", "lang-python")
          const langMatch = className.match(/(?:language|lang)-(\w+)/);
          if (langMatch) {
            language = langMatch[1];
            type = language;
          }

          // Only include longer code blocks (likely to be canvas/document content)
          if (content.length > 100) {
            canvases.push({
              id: `canvas-${canvases.length + 1}`,
              type,
              content: content.trim(),
              language,
              createdAt: new Date().toISOString(),
            });
          }
        } catch (error) {
          console.error('Failed to extract canvas code block:', error);
        }
      }

      // Strategy 2: Look for canvas or interactive indicators
      // Check for buttons or elements suggesting canvas functionality
      const canvasIndicators = await messageElement
        .locator('button:has-text("Canvas"), button:has-text("Open"), [data-canvas]')
        .all();

      if (canvasIndicators.length > 0) {
        console.log(`  Found ${canvasIndicators.length} canvas indicator(s)`);
        // Further extraction logic can be added here as Grok's features become clearer
      }

      // Strategy 3: Look for embedded documents or editors
      // Grok may have specific containers for document content
      const documentContainers = await messageElement
        .locator('[class*="document"], [class*="editor"]')
        .all();

      for (const container of documentContainers) {
        try {
          const content = (await container.textContent()) || '';
          if (content.trim() && content.length > 50) {
            canvases.push({
              id: `canvas-${canvases.length + 1}`,
              type: 'text',
              content: content.trim(),
              createdAt: new Date().toISOString(),
            });
          }
        } catch (error) {
          console.error('Failed to extract document container:', error);
        }
      }
    } catch (error) {
      console.error('Error extracting canvas from Grok message:', error);
    }

    return canvases;
  }

  /**
   * Extract message metadata (thinking, sources, citations, tools)
   *
   * Grok Metadata Detection Strategy:
   * - Thinking: "Think mode" shows reasoning, DeepSearch shows research process
   * - Sources: DeepSearch results with X (Twitter) data sources, web sources
   * - Citations: Real-time information with source links
   * - Search queries: DeepSearch shows search steps
   * - Tools: X search, web search, real-time data access
   *
   * Detection approach:
   * 1. Look for thinking mode indicators
   *    - "Think mode" shows detailed reasoning
   *    - May have "Thinking..." or "Analyzing..." text
   *    - Step-by-step reasoning visible
   * 2. Extract DeepSearch results
   *    - DeepSearch shows sources and research process
   *    - X (Twitter) posts as sources
   *    - Web links with summaries
   * 3. Parse real-time citations
   *    - Grok cites real-time information
   *    - Links to X posts, web articles
   *    - May have timestamps for freshness
   * 4. Detect tool usage
   *    - X search (real-time posts)
   *    - Web search (articles, news)
   *    - Image generation (if enabled)
   *
   * References:
   * - Grok Think mode: https://x.ai/blog/grok-3
   * - DeepSearch: https://x.ai/blog/grok-deepsearch
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element
   * @returns Message metadata or undefined
   */
  async extractMetadata(page: Page, messageElement: Locator): Promise<MessageMetadata | undefined> {
    try {
      // Extract all metadata components
      const thinking = await extractThinking(page, messageElement);
      const sources = await extractSources(page, messageElement);
      const searches = await extractSearchQueries(page, messageElement);
      const tools = await extractToolInvocations(page, messageElement);

      // Extract inline citations from message content
      const content = (await messageElement.textContent()) || '';
      const citations = extractInlineCitations(content);

      // Only return metadata if at least one field is present
      if (
        thinking ||
        sources.length > 0 ||
        searches.length > 0 ||
        tools.length > 0 ||
        citations.length > 0
      ) {
        return {
          thinking,
          sources: sources.length > 0 ? sources : undefined,
          searches: searches.length > 0 ? searches : undefined,
          tools: tools.length > 0 ? tools : undefined,
          citations: citations.length > 0 ? citations : undefined,
        };
      }

      return undefined;
    } catch (error) {
      console.error('Error extracting metadata from Grok message:', error);
      return undefined;
    }
  }

  /**
   * Detect and extract message edit history
   *
   * Grok Edit Detection Strategy:
   * - Edit capabilities similar to other chat services
   * - Detect edit UI elements
   * - Track message versions
   *
   * Detection approach:
   * 1. Look for edit buttons or indicators
   * 2. Check for version metadata
   * 3. Extract edit history if available
   * 4. Determine conversation branches
   *
   * Current implementation:
   * This is a stub implementation that does not detect edits yet.
   * Full implementation requires UI analysis specific to Grok's
   * message editing interface.
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element
   * @returns Edit information or undefined
   */
  async detectEdits(
    page: Page,
    messageElement: Locator,
  ): Promise<{ isEdit: boolean; editOf?: string; version?: number } | undefined> {
    try {
      // Strategy 1: Look for edit button
      const editButton = await messageElement.locator('button:has-text("Edit")').first();
      const hasEditButton = (await editButton.count()) > 0;

      // Strategy 2: Check for edit metadata in attributes
      const editMetadata = await messageElement.getAttribute('data-edit-metadata');
      if (editMetadata) {
        try {
          const parsed = JSON.parse(editMetadata);
          return {
            isEdit: parsed.isEdit || false,
            editOf: parsed.editOf,
            version: parsed.version,
          };
        } catch {
          // Invalid JSON, ignore
        }
      }

      // Strategy 3: Look for version indicators
      const versionIndicator = await messageElement.locator('[data-version]').first();
      const version = await versionIndicator.getAttribute('data-version');
      if (version) {
        const versionNum = parseInt(version, 10);
        return {
          isEdit: versionNum > 1,
          version: versionNum,
        };
      }

      // If edit button exists but no edit metadata found
      if (hasEditButton) {
        return {
          isEdit: false,
          version: 1,
        };
      }

      // No edit indicators found
      return undefined;
    } catch (error) {
      console.error('Error detecting edits in Grok message:', error);
      return undefined;
    }
  }
}
