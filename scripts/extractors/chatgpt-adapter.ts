/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * ChatGPT Service Adapter
 *
 * Implements chat discovery and message extraction for ChatGPT.
 */

import type { Page, Locator } from 'playwright';
import type {
  IChatServiceAdapter,
  ServiceConfig,
  ChatMetadata,
  ChatMessage,
  AttachmentMetadata,
  CanvasMetadata,
  ResearchDocumentMetadata,
  MessageMetadata,
} from '../chat-export-interfaces';
import {
  extractThinking,
  extractSources,
  extractSearchQueries,
  extractToolInvocations,
  extractInlineCitations,
} from '../metadata-extractor';

export class ChatGPTAdapter implements IChatServiceAdapter {
  readonly config: ServiceConfig = {
    name: 'ChatGPT',
    url: 'https://chatgpt.com',
    chatLinkSelector: 'a[href^="/c/"]',
    chatUrlPattern: /\/c\/([a-zA-Z0-9-]+)/,
    messageContainerSelector: '[data-message-author-role]',
    userMessageIndicator: '[data-message-author-role="user"]',
    assistantMessageIndicator: '[data-message-author-role="assistant"]',
    titleSelector: 'h1, [data-testid="conversation-title"]',
  };

  /**
   * List all chats from ChatGPT
   */
  async listChats(page: Page): Promise<ChatMetadata[]> {
    console.log(`Navigating to ${this.config.url}...`);
    await page.goto(this.config.url, { waitUntil: 'networkidle', timeout: 60000 });
    await page.waitForTimeout(2000);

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
   * Extract messages from a ChatGPT chat
   */
  async extractMessages(page: Page, _metadata: ChatMetadata): Promise<ChatMessage[]> {
    const messages: ChatMessage[] = [];

    const messageElements = page.locator('[data-message-author-role]');
    const count = await messageElements.count();
    console.log(`  Found ${count} message elements`);

    for (let i = 0; i < count; i++) {
      const element = messageElements.nth(i);
      const role = await element.getAttribute('data-message-author-role');

      if (role === 'user' || role === 'assistant') {
        // Get the text content, preserving markdown
        const content = await element.textContent();
        messages.push({
          role: role as 'user' | 'assistant',
          content: content?.trim() || '',
        });
      }
    }

    return messages;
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
   * ChatGPT attachments can appear in several forms:
   * - Images: <img> tags with src attributes
   * - Files: Download links or file indicators
   * - Code blocks: May be exportable as files
   *
   * This method extracts metadata without downloading the files.
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element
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
    // ChatGPT renders images as <img> tags within message content
    const images = await messageElement.locator('img[src]').all();
    for (const img of images) {
      try {
        const src = await img.getAttribute('src');
        if (!src) continue;

        // Skip data URLs and small UI icons
        if (src.startsWith('data:')) continue;
        if (src.includes('icon') || src.includes('avatar')) continue;

        // Extract filename from URL or generate one
        const urlObj = new URL(src, 'https://chatgpt.com');
        let filename = urlObj.pathname.split('/').pop() || 'image.png';

        // Ensure filename has an extension
        if (!filename.includes('.')) {
          filename = `image-${Date.now()}.png`;
        }

        // Build relative path (will be completed when downloading)
        const relativePath = `attachments/${_chatId}/${filename}`;

        // Create metadata entry (size will be filled in during download)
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
    // ChatGPT may show files as download links with specific classes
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
   * Extract Canvas documents from a message element
   *
   * ChatGPT Canvas Detection Strategy:
   * - Canvas opens in a side-by-side view for code/text editing
   * - Look for "Canvas" button or link in message
   * - Canvas icon indicators
   * - Code or document previews with edit capabilities
   *
   * Detection approach:
   * 1. Check for "Open in Canvas" or "Canvas" buttons/links
   * 2. Look for canvas-specific attributes or classes
   * 3. Check for code blocks or document content within canvas UI
   * 4. Extract content type from language indicators
   *
   * References:
   * - https://openai.com/index/introducing-canvas/
   * - https://the-decoder.com/openais-chatgpt-gets-a-major-canvas-upgrade-with-html-and-react-code-rendering/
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
      // Strategy 1: Look for "Open in Canvas" or similar buttons
      // These indicate that content can be opened in Canvas view
      const canvasButtons = await messageElement
        .locator('button:has-text("Canvas"), button:has-text("Open"), a:has-text("Canvas")')
        .all();

      if (canvasButtons.length > 0) {
        console.log(`  Found ${canvasButtons.length} canvas indicator(s)`);

        // Try to extract canvas content from the message
        // Canvas content is often in code blocks or specific containers
        const codeBlocks = await messageElement.locator('pre code, .code-block').all();

        for (const codeBlock of codeBlocks) {
          try {
            // Extract content
            const content = (await codeBlock.textContent()) || '';
            if (!content.trim()) continue;

            // Determine language/type from class attributes
            const className = (await codeBlock.getAttribute('class')) || '';
            let type = 'text';
            let language: string | undefined;

            // Parse language from class (e.g., "language-javascript", "lang-python")
            const langMatch = className.match(/(?:language|lang)-(\w+)/);
            if (langMatch) {
              language = langMatch[1];
              type = language;
            }

            // Check parent <pre> for language indicators
            if (!language) {
              const preElement = await codeBlock.evaluateHandle(el => el.parentElement);
              if (preElement) {
                const preClass = await preElement.evaluate(el => el?.className || '');
                const preLangMatch = preClass.match(/(?:language|lang)-(\w+)/);
                if (preLangMatch) {
                  language = preLangMatch[1];
                  type = language;
                }
              }
            }

            // Create canvas metadata
            const canvas: CanvasMetadata = {
              id: `canvas-${canvases.length + 1}`,
              type,
              content,
              language,
              createdAt: new Date().toISOString(),
            };

            canvases.push(canvas);
          } catch (error) {
            console.error('Failed to extract canvas content from code block:', error);
          }
        }
      }

      // Strategy 2: Look for canvas iframe or embedded editor
      // Canvas may render in an iframe with specific attributes
      const canvasIframes = await messageElement
        .locator('iframe[title*="Canvas"], iframe[data-canvas]')
        .all();

      for (const iframe of canvasIframes) {
        try {
          // Try to extract content from iframe
          // Note: This may be limited by same-origin policy
          const src = await iframe.getAttribute('src');
          if (src) {
            console.log('  Found canvas iframe:', src);
            // Content extraction from iframe would require additional navigation
            // This is a placeholder for future enhancement
          }
        } catch (error) {
          console.error('Failed to extract canvas from iframe:', error);
        }
      }

      // Strategy 3: Look for canvas-specific data attributes
      // ChatGPT may use data attributes to mark canvas content
      const canvasElements = await messageElement.locator('[data-canvas-id]').all();

      for (const element of canvasElements) {
        try {
          const canvasId = await element.getAttribute('data-canvas-id');
          const content = (await element.textContent()) || '';
          const type = (await element.getAttribute('data-canvas-type')) || 'text';

          if (content.trim() && canvasId) {
            canvases.push({
              id: canvasId,
              type,
              content: content.trim(),
              createdAt: new Date().toISOString(),
            });
          }
        } catch (error) {
          console.error('Failed to extract canvas from data attribute:', error);
        }
      }
    } catch (error) {
      console.error('Error extracting canvas from ChatGPT message:', error);
    }

    return canvases;
  }

  /**
   * Extract thinking trace from ChatGPT Deep Research sidebar
   *
   * ChatGPT Deep Research shows a "Research completed in X seconds" link
   * that opens a sidebar containing:
   * - Research plan/outline
   * - Search queries performed with timestamps
   * - Sources found for each query
   * - Reasoning/synthesis steps
   *
   * This method:
   * 1. Looks for the "Research completed in..." button/link
   * 2. Clicks it to open the sidebar
   * 3. Extracts the thinking trace content
   * 4. Closes the sidebar
   * 5. Returns the plan and queries
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element containing the research
   * @returns Object with plan and queries, or undefined if not found
   */
  async extractResearchThinkingTrace(
    page: Page,
    messageElement: Locator,
  ): Promise<{ plan?: string; queries?: string[] } | undefined> {
    try {
      // Look for "Research completed in..." link/button
      // Common patterns:
      // - "Research completed in X seconds"
      // - "View research process"
      // - "Show research steps"
      const researchLinkPatterns = [
        'button:has-text("Research completed")',
        'button:has-text("research")',
        'a:has-text("Research completed")',
        '[data-testid*="research"]',
      ];

      let researchLink: Locator | undefined;
      for (const pattern of researchLinkPatterns) {
        const links = await messageElement.locator(pattern).all();
        if (links.length > 0) {
          researchLink = links[0];
          console.log(`  Found research link using pattern: ${pattern}`);
          break;
        }
      }

      if (!researchLink) {
        // Try searching in the entire page for the research button near this message
        const pageButtons = await page.locator('button:has-text("Research completed")').all();
        if (pageButtons.length > 0) {
          researchLink = pageButtons[0]; // Take the first one (most recent)
          console.log('  Found research button on page');
        }
      }

      if (!researchLink) {
        console.log('  No research thinking trace link found');
        return undefined;
      }

      console.log('  Clicking research link to open sidebar...');

      // Click the link to open sidebar
      await researchLink.click();

      // Wait for a new dialog/sidebar to appear
      try {
        await page.waitForSelector('[role="dialog"]', { timeout: 3000 });
      } catch {
        console.log('  No new dialog appeared, checking other patterns...');
      }

      await page.waitForTimeout(1000);

      // Look for sidebar element
      // ChatGPT Deep Research uses various patterns for the sidebar/modal
      // Prioritize dialogs and modals that appeared after clicking
      const sidebarPatterns = [
        '[role="dialog"]', // Highest priority - modals
        '[role="complementary"]',
        '[data-testid*="research"]',
        '[data-testid*="thinking"]',
        '[data-testid*="sidebar"]',
        '[data-testid*="panel"]',
        '[class*="modal"]',
        '[class*="drawer"]',
        '[class*="panel"]',
        'aside',
        '.sidebar',
        '[class*="sidebar"]',
      ];

      let sidebar: Locator | undefined;
      for (const pattern of sidebarPatterns) {
        try {
          const sidebars = await page.locator(pattern).all();
          for (const potentialSidebar of sidebars) {
            // Check if this sidebar is visible and contains research content
            const isVisible = await potentialSidebar.isVisible();
            if (!isVisible) continue;

            const sidebarText = await potentialSidebar.textContent();
            if (!sidebarText || sidebarText.length < 100) continue;

            // Filter out navigation sidebars
            // Navigation sidebars typically contain: "Chat history", "New chat", "Search chats", etc.
            const isNavigationSidebar =
              sidebarText.includes('Chat history') ||
              sidebarText.includes('New chat') ||
              sidebarText.includes('Search chats') ||
              sidebarText.includes('Explore GPTs') ||
              sidebarText.includes('Your chats');

            if (isNavigationSidebar) {
              console.log('  Skipping navigation sidebar');
              continue;
            }

            // Check if this sidebar contains SPECIFIC research thinking trace patterns
            // The research sidebar should have very specific content about the research process
            const hasResearchTraceContent =
              (sidebarText.toLowerCase().includes('research') &&
                (sidebarText.toLowerCase().includes('complete') ||
                  sidebarText.toLowerCase().includes('process') ||
                  sidebarText.toLowerCase().includes('step'))) ||
              sidebarText.toLowerCase().includes('web search') ||
              sidebarText.toLowerCase().includes('searching the web') ||
              sidebarText.toLowerCase().includes('analyzed') ||
              sidebarText.toLowerCase().includes('synthesiz') ||
              (sidebarText.toLowerCase().includes('found') &&
                sidebarText.toLowerCase().includes('source'));

            if (hasResearchTraceContent) {
              sidebar = potentialSidebar;
              console.log(`  Found research thinking trace sidebar using pattern: ${pattern}`);
              break;
            }
          }
          if (sidebar) break;
        } catch {
          // Continue to next pattern
          continue;
        }
      }

      if (!sidebar) {
        // Fallback: try to find any new element that appeared after clicking
        // Look for elements with a lot of text that appeared recently
        console.log('  Trying fallback: looking for any large text container...');
        const allDivs = await page.locator('div').all();
        for (const div of allDivs) {
          try {
            const isVisible = await div.isVisible();
            if (!isVisible) continue;

            const text = await div.textContent();
            if (text && text.length > 500 && text.toLowerCase().includes('research')) {
              sidebar = div;
              console.log('  Found sidebar using fallback method');
              break;
            }
          } catch {
            continue;
          }
        }
      }

      if (!sidebar) {
        console.log('  Sidebar not found after clicking research link');
        return undefined;
      }

      // Extract all text content from sidebar
      const sidebarContent = (await sidebar.textContent()) || '';
      console.log(`  Sidebar content length: ${sidebarContent.length} chars`);

      // Debug: print first 200 chars of sidebar content
      if (sidebarContent.length > 0) {
        const preview = sidebarContent.substring(0, 200).replace(/\s+/g, ' ');
        console.log(`  Sidebar preview: ${preview}...`);
      }

      // Extract research plan
      // ChatGPT's sidebar format: "ActivityXX SourcesTitle...ChatGPT[thinking text]"
      // The thinking/plan text comes after "ChatGPT"
      let plan: string | undefined;

      // Strategy 1: Look for text after "ChatGPT" in the sidebar
      const chatgptMatch = sidebarContent.match(
        /ChatGPT\s*(.+?)(?=\n\n|Activity|\d+\s+Sources|$)/s,
      );
      if (chatgptMatch && chatgptMatch[1].trim().length > 50) {
        plan = chatgptMatch[1].trim();
        console.log('  Extracted research plan from ChatGPT thinking section');
      } else {
        // Strategy 2: Look for explicit plan sections
        const planMatch = sidebarContent.match(
          /(?:Research Plan|Outline|Approach)[:\n\s]+(.+?)(?=\n\n|\n[A-Z]|$)/s,
        );
        if (planMatch) {
          plan = planMatch[1].trim();
          console.log('  Extracted research plan from explicit section');
        } else {
          // Fallback: take first substantial content after filtering out headers
          const cleanedContent = sidebarContent.replace(/^Activity\s*\d+\s+Sources.*?\n/i, '');
          const lines = cleanedContent.split('\n').filter(l => l.trim().length > 50);
          if (lines.length > 0) {
            plan = lines[0].trim();
            console.log('  Extracted research plan (fallback)');
          }
        }
      }

      // Extract search queries
      // ChatGPT's research sidebar contains "Searched for X" entries
      const queries: string[] = [];

      // Primary strategy: Extract "Searched for" entries
      // Pattern: "Searched for [query]ChatGPT" or "Searched for [query]\n"
      const searchedForPattern = /Searched for\s+([^C\n]+?)(?=ChatGPT|Read|Searched|$)/gi;
      let match;
      while ((match = searchedForPattern.exec(sidebarContent)) !== null) {
        const query = match[1].trim();
        if (query && query.length > 5 && query.length < 200 && !queries.includes(query)) {
          queries.push(query);
        }
      }

      // Secondary strategy: Look for other explicit search patterns
      if (queries.length < 5) {
        const otherPatterns = [
          /Searching[:\s]+([^C\n]+?)(?=ChatGPT|Read|Searched|$)/gi,
          /Search query[:\s]+([^C\n]+?)(?=ChatGPT|Read|$)/gi,
        ];

        for (const pattern of otherPatterns) {
          let m;
          while ((m = pattern.exec(sidebarContent)) !== null) {
            const query = m[1].trim();
            if (query && query.length > 5 && query.length < 200 && !queries.includes(query)) {
              queries.push(query);
            }
          }
        }
      }

      if (queries.length > 0) {
        console.log(`  Extracted ${queries.length} search queries from sidebar`);
      } else {
        console.log('  No search queries found in sidebar');
      }

      // Close sidebar by clicking close button or pressing Escape
      try {
        const closeButton = await sidebar
          .locator('button[aria-label*="close"], button[aria-label*="Close"]')
          .first();
        if ((await closeButton.count()) > 0) {
          await closeButton.click();
        } else {
          // Try pressing Escape key
          await page.keyboard.press('Escape');
        }
        await page.waitForTimeout(500);
      } catch {
        // Ignore errors when closing sidebar
        console.log('  Could not close sidebar, continuing...');
      }

      return {
        plan: plan || undefined,
        queries: queries.length > 0 ? queries : undefined,
      };
    } catch (error) {
      console.error('Error extracting research thinking trace:', error);
      return undefined;
    }
  }

  /**
   * Extract Deep Research document from a message element
   *
   * ChatGPT Deep Research Detection Strategy:
   * - Very long-form messages (5000+ characters)
   * - Hierarchical structure with h1 title and multiple h2 sections
   * - "Sources:" section with extensive citations
   * - Professional report formatting
   * - No export buttons (content extracted directly from DOM)
   *
   * Detection approach:
   * 1. Check message length (research documents are very long)
   * 2. Look for h1 title element (main heading)
   * 3. Verify multiple h2 section headings
   * 4. Find "Sources:" or similar citations section
   * 5. Extract structured content and convert to markdown
   *
   * References:
   * - ChatGPT Deep Research: https://openai.com/index/introducing-chatgpt-pro/
   * - Example structure: Title (h1) → Sections (h2) → Content (p/list) → Sources
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element
   * @param chatId - Chat ID for organizing research documents
   * @returns Research document metadata or undefined
   */
  async extractResearchDocument(
    page: Page,
    messageElement: Locator,
    chatId: string,
  ): Promise<ResearchDocumentMetadata | undefined> {
    try {
      // Get message text length to check if this could be a research document
      const textContent = (await messageElement.textContent()) || '';
      const textLength = textContent.length;

      // Deep research documents are typically very long (5000+ chars)
      if (textLength < 5000) {
        return undefined;
      }

      // Check for h1 title (research documents have a main title)
      const h1Elements = await messageElement.locator('h1').all();
      if (h1Elements.length === 0) {
        return undefined;
      }

      // Check for multiple h2 sections (research documents are structured)
      const h2Elements = await messageElement.locator('h2').all();
      if (h2Elements.length < 2) {
        return undefined;
      }

      console.log(
        `  *** Detected deep research document (${textLength} chars, ${h2Elements.length} sections) ***`,
      );

      // Extract title
      const title = (await h1Elements[0].textContent())?.trim() || 'Research Document';

      // Extract sections
      const sections: Array<{ heading: string; content: string; level: number }> = [];

      // Extract all headings and their content
      const allHeadings = await messageElement.locator('h1, h2, h3, h4, h5, h6').all();

      for (let i = 0; i < allHeadings.length; i++) {
        const heading = allHeadings[i];
        const headingText = (await heading.textContent())?.trim() || '';
        const tagName = await heading.evaluate(el => el.tagName);
        const level = parseInt(tagName.substring(1)); // h1 → 1, h2 → 2, etc.

        // Extract content between this heading and the next
        // This is a simplified approach - in practice, we'd walk the DOM more carefully
        let content = '';

        try {
          // Get all siblings between this heading and the next
          const nextHeading = i < allHeadings.length - 1 ? allHeadings[i + 1] : null;

          if (nextHeading) {
            // Get content between current and next heading
            content = await heading.evaluate(
              (el, nextEl) => {
                let text = '';
                let current = el.nextElementSibling;

                while (current && current !== nextEl) {
                  // Skip if this is a heading
                  if (/^H[1-6]$/.test(current.tagName)) {
                    break;
                  }
                  text += current.textContent + '\n\n';
                  current = current.nextElementSibling;
                }

                return text.trim();
              },
              await nextHeading.elementHandle(),
            );
          } else {
            // Last section - get all remaining content
            content = await heading.evaluate(el => {
              let text = '';
              let current = el.nextElementSibling;

              while (current) {
                text += current.textContent + '\n\n';
                current = current.nextElementSibling;
              }

              return text.trim();
            });
          }
        } catch (error) {
          console.error('Failed to extract section content:', error);
        }

        sections.push({
          heading: headingText,
          content,
          level,
        });
      }

      // Extract sources
      const sources = await extractSources(page, messageElement);

      // Also look for links in a "Sources:" section
      const sourcesHeading = allHeadings.find(async h =>
        (await h.textContent())?.toLowerCase().includes('source'),
      );

      if (sourcesHeading && sources.length === 0) {
        // Extract all links after the sources heading
        const links = await messageElement.locator('a[href^="http"]').all();

        for (const link of links) {
          try {
            const url = (await link.getAttribute('href')) || '';
            const linkText = (await link.textContent())?.trim() || '';

            sources.push({
              url,
              title: linkText,
            });
          } catch (error) {
            console.error('Failed to extract source link:', error);
          }
        }
      }

      // Generate markdown content
      let markdownContent = `# ${title}\n\n`;

      // Add sections (skip h1 which is the title)
      for (const section of sections) {
        if (section.level === 1) continue; // Skip main title

        const headingPrefix = '#'.repeat(section.level);
        markdownContent += `${headingPrefix} ${section.heading}\n\n`;

        if (section.content) {
          markdownContent += `${section.content}\n\n`;
        }
      }

      // Add sources section if not already present
      if (sources.length > 0 && !markdownContent.toLowerCase().includes('sources:')) {
        markdownContent += '## Sources\n\n';
        for (const source of sources) {
          markdownContent += `- [${source.title || source.url}](${source.url})\n`;
        }
      }

      // Calculate word count
      const wordCount = markdownContent.split(/\s+/).length;

      // Extract thinking trace from sidebar (plan + queries)
      console.log('  Attempting to extract thinking trace from research sidebar...');
      const thinkingTrace = await this.extractResearchThinkingTrace(page, messageElement);

      // Extract search queries
      // Priority: sidebar -> inline text
      let queries: string[] | undefined;
      if (thinkingTrace?.queries && thinkingTrace.queries.length > 0) {
        queries = thinkingTrace.queries;
        console.log(`  Using ${queries.length} queries from thinking trace`);
      } else {
        // Fallback: try inline extraction
        queries = await extractSearchQueries(page, messageElement);
        if (queries.length > 0) {
          console.log(`  Found ${queries.length} queries from inline text`);
        }
      }

      // Extract research plan
      // Priority: sidebar -> document sections
      let plan: string | undefined;
      if (thinkingTrace?.plan) {
        plan = thinkingTrace.plan;
        console.log('  Using research plan from thinking trace');
      } else {
        // Fallback: look for plan section in document
        const planSection = sections.find(
          s =>
            s.heading.toLowerCase().includes('plan') ||
            s.heading.toLowerCase().includes('outline') ||
            s.heading.toLowerCase().includes('approach'),
        );

        if (planSection) {
          plan = planSection.content;
          console.log('  Found research plan/outline in document');
        }
      }

      return {
        id: `research-${chatId}-${Date.now()}`,
        title,
        content: markdownContent,
        sections,
        sources,
        generatedAt: new Date().toISOString(),
        format: 'markdown',
        wordCount,
        queries,
        plan,
      };
    } catch (error) {
      console.error('Error extracting deep research document from ChatGPT message:', error);
      return undefined;
    }
  }

  /**
   * Extract message metadata (thinking, sources, citations, tools)
   *
   * ChatGPT Metadata Detection Strategy:
   * - Thinking: "Thinking..." indicator, expandable sections, deep research mode
   * - Sources: Web search results shown below message, numbered citations
   * - Citations: Inline [1], [2], etc. with links to sources
   * - Search queries: May be shown in thinking section
   * - Tools: Web search, code interpreter indicators
   *
   * Detection approach:
   * 1. Look for thinking indicators (buttons, sections)
   * 2. Check for source/citation sections
   * 3. Extract numbered citations from content
   * 4. Parse search queries from metadata
   * 5. Detect tool usage indicators
   *
   * References:
   * - ChatGPT search: https://help.openai.com/en/articles/8077698-how-do-i-use-chatgpt-search
   * - Deep research mode: https://openai.com/index/introducing-chatgpt-pro/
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
      console.error('Error extracting metadata from ChatGPT message:', error);
      return undefined;
    }
  }

  /**
   * Detect and extract message edit history
   *
   * ChatGPT Edit Detection Strategy:
   * - Messages may have "Edit" buttons (typically on hover)
   * - Multiple versions of same message may be visible
   * - Edit indicators in UI (version numbers, timestamps)
   * - Previous/next version navigation buttons
   *
   * Detection approach:
   * 1. Look for "Edit" button or edit indicators
   * 2. Check for version navigation (previous/next)
   * 3. Extract edit metadata if available
   * 4. Determine if this is an edited version
   *
   * Current implementation:
   * This is a stub implementation that does not detect edits yet.
   * Full implementation requires UI analysis and may need to:
   * - Click edit buttons to reveal versions
   * - Navigate version history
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
      // Strategy 1: Look for edit button or edit indicators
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

      // If edit button exists but no edit metadata found, this might support editing
      // but current message is not an edit
      if (hasEditButton) {
        return {
          isEdit: false,
          version: 1,
        };
      }

      // No edit indicators found
      return undefined;
    } catch (error) {
      console.error('Error detecting edits in ChatGPT message:', error);
      return undefined;
    }
  }
}
