/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * DeepSeek Service Adapter
 *
 * Implements chat discovery and message extraction for DeepSeek.
 *
 * UI Investigation Notes:
 * - DeepSeek uses a modern chat interface similar to ChatGPT/Claude
 * - Sidebar contains chat history with links to individual conversations
 * - Messages likely use role-based attributes or classes for user/assistant distinction
 * - Features "DeepThink" mode for extended reasoning (similar to Claude's extended thinking)
 * - Features "Search" mode for web-augmented responses
 * - URL pattern: https://chat.deepseek.com/chat/[chat-id]
 *
 * Selector Discovery Strategy:
 * The selectors below are based on common patterns from similar services.
 * They need to be verified and updated after manual UI exploration:
 * 1. Chat links: Look for sidebar links with /chat/ or /c/ paths
 * 2. Messages: Check for data-role, data-message-author-role, or role attributes
 * 3. User messages: May have edit buttons or specific class names
 * 4. Assistant messages: May have feedback buttons or model indicator
 * 5. DeepThink content: Look for thinking/reasoning sections or expandable areas
 * 6. Search results: Look for source citations or web search indicators
 *
 * TODO: Verify and update selectors after manual login and UI inspection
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
} from '../metadata-extractor.js';

export class DeepSeekAdapter implements IChatServiceAdapter {
  readonly config: ServiceConfig = {
    name: 'DeepSeek',
    url: 'https://chat.deepseek.com',
    // Chat link selector: DeepSeek likely uses /chat/ URLs for conversations
    // Common patterns: a[href^="/chat/"], a[href*="/chat/"], or similar
    chatLinkSelector: 'a[href^="/chat/"]',
    // Chat URL pattern: Extracts chat ID from URL
    // Pattern matches: /chat/abc123 or /chat/abc-123-def
    chatUrlPattern: /\/chat\/([a-zA-Z0-9-_]+)/,
    // Message container: Look for elements with role or data-role attributes
    // Common patterns: [data-role], [data-message-author-role], div[role="group"]
    messageContainerSelector: '[data-role], [data-message-author-role]',
    // User message indicator: May use data-role="user" or similar
    userMessageIndicator: '[data-role="user"], [data-message-author-role="user"]',
    // Assistant message indicator: May use data-role="assistant" or similar
    assistantMessageIndicator: '[data-role="assistant"], [data-message-author-role="assistant"]',
    // Title selector: Chat title may be in h1, header, or title element
    titleSelector: 'h1, header [class*="title"], [data-testid="conversation-title"]',
  };

  /**
   * List all chats from DeepSeek
   *
   * Strategy:
   * 1. Navigate to the main chat page
   * 2. Wait for sidebar to load (may need to open sidebar if collapsed)
   * 3. Extract chat links from sidebar navigation
   * 4. Parse chat IDs and titles from links
   *
   * Note: DeepSeek may require opening the sidebar menu first.
   * Check for hamburger menu button if chat list is not visible.
   */
  async listChats(page: Page): Promise<ChatMetadata[]> {
    console.log(`Navigating to ${this.config.url}...`);
    await page.goto(this.config.url, { waitUntil: 'networkidle', timeout: 60000 });
    await page.waitForTimeout(2000);

    // Try to open sidebar if it's collapsed
    // Look for menu button, hamburger icon, or sidebar toggle
    try {
      const sidebarButton = page.locator(
        'button[aria-label*="menu"], button[aria-label*="Menu"], button:has-text("☰")',
      );
      if ((await sidebarButton.count()) > 0) {
        console.log('  Opening sidebar menu...');
        await sidebarButton.first().click();
        await page.waitForTimeout(1000);
      }
    } catch {
      console.log('  Sidebar may already be open or no toggle found');
    }

    // Extract chat links from sidebar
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
   * Extract messages from a DeepSeek chat
   *
   * Strategy:
   * This method tries multiple extraction patterns in order of preference:
   * 1. Data attributes (data-role, data-message-author-role) - most reliable
   * 2. Custom elements or semantic HTML - if DeepSeek uses web components
   * 3. Button proximity - find Edit/Copy buttons near messages
   * 4. Class-based detection - fallback if other methods fail
   *
   * The implementation uses browser-side JavaScript for efficiency.
   *
   * Note: Update this method after discovering DeepSeek's actual DOM structure.
   */
  async extractMessages(page: Page, _metadata: ChatMetadata): Promise<ChatMessage[]> {
    // Use page.evaluate to extract messages in browser context
    const messagesData = (await page.evaluate(`
      (() => {
        const messages = [];

        // Strategy 1: Try data-role or data-message-author-role attributes
        // This is the most common pattern (used by ChatGPT, etc.)
        const roleElements = document.querySelectorAll('[data-role], [data-message-author-role]');

        if (roleElements.length > 0) {
          roleElements.forEach((element, index) => {
            const role = element.getAttribute('data-role') || element.getAttribute('data-message-author-role');

            if (role === 'user' || role === 'assistant') {
              const content = element.textContent?.trim() || '';
              if (content) {
                messages.push({
                  role: role,
                  content: content,
                  index: index,
                });
              }
            }
          });
        }

        // Strategy 2: Try custom elements or specific class patterns
        // DeepSeek might use custom web components or specific CSS classes
        if (messages.length === 0) {
          // Look for user messages (may have class like "user-message" or similar)
          const userMessages = document.querySelectorAll('[class*="user-message"], [class*="UserMessage"]');
          userMessages.forEach((element, index) => {
            const content = element.textContent?.trim() || '';
            if (content) {
              messages.push({
                role: 'user',
                content: content,
                index: index * 2,
              });
            }
          });

          // Look for assistant messages
          const assistantMessages = document.querySelectorAll('[class*="assistant-message"], [class*="AssistantMessage"], [class*="bot-message"]');
          assistantMessages.forEach((element, index) => {
            const content = element.textContent?.trim() || '';
            if (content) {
              messages.push({
                role: 'assistant',
                content: content,
                index: index * 2 + 1,
              });
            }
          });
        }

        // Strategy 3: Button proximity detection
        // Find messages by looking for Edit/Copy buttons (similar to Grok adapter)
        if (messages.length === 0) {
          const editButtons = document.querySelectorAll('button[aria-label="Edit"], button:has-text("Edit")');
          editButtons.forEach((btn) => {
            let container = btn.parentElement;
            let attempts = 0;
            while (container && attempts < 10) {
              const paragraphs = container.querySelectorAll('p');
              const validPs = Array.from(paragraphs).filter(p => !p.closest('button'));
              if (validPs.length > 0) {
                const texts = validPs.map(p => p.textContent?.trim()).filter(Boolean);
                if (texts.length > 0) {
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

          // Look for assistant messages via Copy/Like buttons
          const assistantButtons = document.querySelectorAll('button[aria-label="Copy"], button[aria-label="Like"], button:has-text("Copy")');
          assistantButtons.forEach((btn) => {
            let container = btn.parentElement;
            let attempts = 0;
            while (container && attempts < 10) {
              const paragraphs = container.querySelectorAll('p');
              const validPs = Array.from(paragraphs).filter(p => !p.closest('button'));
              if (validPs.length > 0) {
                const texts = validPs.map(p => p.textContent?.trim()).filter(Boolean);
                if (texts.length > 0) {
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
        }

        // Sort by index to maintain conversation order
        return messages.sort((a, b) => a.index - b.index);
      })()
    `)) as Array<{ index: number; role: 'user' | 'assistant'; content: string }>;

    console.log(`  Found ${messagesData.length} messages via DOM extraction`);

    // Convert to ChatMessage format (without index)
    return messagesData.map(({ role, content }) => ({ role, content }));
  }

  /**
   * Scroll through chat to load all messages (handles lazy loading)
   *
   * DeepSeek likely uses infinite scroll/lazy loading like other modern chat UIs.
   * This method scrolls bidirectionally to ensure all messages are loaded:
   * 1. Scroll up to load older messages
   * 2. Scroll down to ensure all messages are in DOM
   * 3. Wait for stability (no more height changes)
   *
   * Strategy:
   * - Find the main scrollable container (usually <main> or document.body)
   * - Scroll to top, wait for new content to load
   * - Scroll to bottom, wait for new content to load
   * - Repeat until height stabilizes (no new content)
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
   *
   * This is the primary method for complete chat download.
   * It ensures all messages are loaded via scrolling before extraction.
   *
   * Process:
   * 1. Wait for initial page hydration
   * 2. Scroll through chat to trigger lazy loading
   * 3. Extract all messages from DOM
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
   * DeepSeek Attachment Detection Strategy:
   * - Images: Look for <img> tags with src attributes
   * - Files: Look for download links or file upload indicators
   * - Filter out UI icons, avatars, and data URLs
   *
   * Common attachment patterns:
   * - Images embedded in messages (user uploads or AI-generated)
   * - File download links with download attribute
   * - Upload indicators showing attached files
   *
   * This method extracts metadata without downloading files.
   * Actual file downloads happen later in the export process.
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element
   * @param chatId - Chat ID for organizing attachments
   * @returns Array of attachment metadata
   */
  async extractAttachments(
    page: Page,
    messageElement: Locator,
    chatId: string,
  ): Promise<AttachmentMetadata[]> {
    const attachments: AttachmentMetadata[] = [];

    try {
      // Extract images from message
      // DeepSeek likely renders images as <img> tags within message content
      const images = await messageElement.locator('img[src]').all();
      for (const img of images) {
        try {
          const src = await img.getAttribute('src');
          if (!src) continue;

          // Skip data URLs and small UI icons
          if (src.startsWith('data:')) continue;
          if (src.includes('icon') || src.includes('avatar')) continue;

          // Extract filename from URL or generate one
          const urlObj = new URL(src, 'https://chat.deepseek.com');
          let filename = urlObj.pathname.split('/').pop() || 'image.png';

          // Ensure filename has an extension
          if (!filename.includes('.')) {
            filename = `image-${Date.now()}.png`;
          }

          // Build relative path
          const relativePath = `attachments/${chatId}/${filename}`;

          // Create metadata entry (size and type will be filled during download)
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
      // Look for links with download attribute or file paths
      const fileLinks = await messageElement.locator('a[download], a[href*="/file/"]').all();
      for (const link of fileLinks) {
        try {
          const href = await link.getAttribute('href');
          if (!href) continue;

          // Get download attribute or filename from href
          const downloadAttr = await link.getAttribute('download');
          const filename = downloadAttr || href.split('/').pop() || 'file';

          // Build relative path
          const relativePath = `attachments/${chatId}/${filename}`;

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
    } catch (error) {
      console.error('Error extracting attachments from DeepSeek message:', error);
    }

    return attachments;
  }

  /**
   * Extract Canvas/Artifact documents from a message element
   *
   * DeepSeek Canvas Detection Strategy:
   * - Look for code blocks that may represent canvas content
   * - Check for interactive elements or document editors
   * - DeepSeek may have similar features to ChatGPT Canvas or Claude Artifacts
   *
   * Detection approach:
   * 1. Check for substantial code blocks (>100 chars)
   * 2. Look for canvas/artifact indicators (buttons, attributes)
   * 3. Extract language/type from class attributes
   * 4. Look for embedded documents or interactive previews
   *
   * Note: DeepSeek's canvas features are not well-documented.
   * This implementation provides a foundation that can be expanded
   * as more information becomes available.
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element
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
      // Extract substantial code blocks that may be canvas content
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
          // Shorter snippets are probably just inline examples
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

      // Strategy 2: Look for canvas indicators
      // Check for buttons or elements suggesting canvas/artifact functionality
      const canvasIndicators = await messageElement
        .locator(
          'button:has-text("Canvas"), button:has-text("Open"), button:has-text("Artifact"), [data-canvas]',
        )
        .all();

      if (canvasIndicators.length > 0) {
        console.log(`  Found ${canvasIndicators.length} canvas indicator(s)`);
        // If canvas indicators are found, try to extract associated content
        // This may require clicking buttons or navigating to canvas view
        // Placeholder for future enhancement
      }

      // Strategy 3: Look for embedded documents or interactive previews
      // DeepSeek may use iframes or specific containers for interactive content
      const documentContainers = await messageElement
        .locator('[class*="document"], [class*="editor"], [class*="preview"]')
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
      console.error('Error extracting canvas from DeepSeek message:', error);
    }

    return canvases;
  }

  /**
   * Extract message metadata (thinking, sources, citations, tools)
   *
   * DeepSeek Metadata Detection Strategy:
   * - Thinking: "DeepThink" mode shows extended reasoning (similar to Claude)
   * - Sources: "Search" mode provides web sources and citations
   * - Citations: Numbered citations linking to sources
   * - Search queries: May be shown in search mode
   * - Tools: Web search, code execution (if available)
   *
   * Detection approach:
   * 1. Look for DeepThink indicators
   *    - Extended reasoning sections
   *    - "Thinking...", "Analyzing...", or similar text
   *    - Expandable thinking sections
   * 2. Extract search mode results
   *    - Web sources with URLs
   *    - Source snippets and summaries
   *    - Citation links
   * 3. Parse inline citations
   *    - Numbered citations [1], [2], etc.
   *    - Match citations to source list
   * 4. Detect tool usage
   *    - Web search indicators
   *    - Code execution results (if enabled)
   *
   * References:
   * - DeepThink: Extended reasoning mode for complex problems
   * - Search: Web-augmented responses with source citations
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element
   * @returns Message metadata or undefined
   */
  async extractMetadata(page: Page, messageElement: Locator): Promise<MessageMetadata | undefined> {
    try {
      // Extract all metadata components using shared utilities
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
      console.error('Error extracting metadata from DeepSeek message:', error);
      return undefined;
    }
  }

  /**
   * Detect and extract message edit history
   *
   * DeepSeek Edit Detection Strategy:
   * - Messages may be editable (similar to other chat services)
   * - Look for edit buttons or indicators
   * - Track message versions and branching
   *
   * Detection approach:
   * 1. Look for "Edit" button on messages
   * 2. Check for edit metadata in attributes
   * 3. Look for version indicators
   * 4. Determine if message is an edit of another
   *
   * Current implementation:
   * This is a stub implementation that does not detect edits yet.
   * Full implementation requires UI analysis and may need to:
   * - Click edit buttons to reveal versions
   * - Navigate edit history
   * - Track edit timestamps
   * - Correlate edits with responses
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
      console.error('Error detecting edits in DeepSeek message:', error);
      return undefined;
    }
  }
}
