/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Gemini Service Adapter
 *
 * Implements chat discovery and message extraction for Gemini.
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

export class GeminiAdapter implements IChatServiceAdapter {
  readonly config: ServiceConfig = {
    name: 'Gemini',
    url: 'https://gemini.google.com',
    chatListUrl: 'https://gemini.google.com/app',
    chatLinkSelector: 'a.conversation, a[class*="conversation"]',
    chatUrlPattern: /\/app\/([a-zA-Z0-9]+)/,
    messageContainerSelector: 'user-query, model-response',
    userMessageIndicator: 'user-query',
    assistantMessageIndicator: 'model-response',
    titleSelector: 'button[aria-label*="conversation"] div, button[aria-label*="menu"] div',
  };

  /**
   * Navigate to chat list
   * Gemini needs domcontentloaded instead of networkidle due to continuous background activity
   */
  async navigateToChatList(page: Page): Promise<void> {
    const listUrl = this.config.chatListUrl || this.config.url;
    console.log(`Navigating to ${listUrl}...`);
    await page.goto(listUrl, { waitUntil: 'domcontentloaded', timeout: 60000 });
    await page.waitForTimeout(2000);
  }

  /**
   * List all chats from Gemini
   */
  async listChats(page: Page): Promise<ChatMetadata[]> {
    await this.navigateToChatList(page);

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
   * Extract messages from a Gemini chat
   *
   * Gemini uses custom elements: user-query and model-response
   */
  async extractMessages(page: Page, _metadata: ChatMetadata): Promise<ChatMessage[]> {
    // Use page.evaluate to extract messages in browser context
    const messagesData = (await page.evaluate(`
      (() => {
        const messages = [];

        // Get user queries
        const userQueries = document.querySelectorAll('user-query');
        userQueries.forEach((uq, i) => {
          const text = uq.textContent?.trim();
          // Remove button text like "Copy prompt" and "Edit"
          const cleanText = text?.replace(/Copy prompt|Edit/g, '').trim();
          if (cleanText) {
            messages.push({
              index: i * 2,
              role: 'user',
              content: cleanText,
            });
          }
        });

        // Get model responses
        const modelResponses = document.querySelectorAll('model-response');
        modelResponses.forEach((mr, i) => {
          // Get paragraphs within the response
          const paragraphs = mr.querySelectorAll('p');
          const content = Array.from(paragraphs).map(p => p.textContent?.trim()).filter(Boolean).join('\\n\\n');
          // Remove button text
          const cleanContent = content?.replace(/Good response|Bad response|Redo|Copy|Show more options|Listen/g, '').trim();
          if (cleanContent) {
            messages.push({
              index: i * 2 + 1,
              role: 'assistant',
              content: cleanContent,
            });
          }
        });

        // Sort by index to maintain conversation order
        return messages.sort((a, b) => a.index - b.index);
      })()
    `)) as Array<{ index: number; role: 'user' | 'assistant'; content: string }>;

    console.log(`  Found ${messagesData.length} messages via custom elements`);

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
    // Wait for initial hydration (shorter for Gemini due to domcontentloaded)
    await page.waitForTimeout(2000);

    // Scroll through the chat to load all messages (handles lazy loading / infinite scroll)
    await this.scrollChatToLoadAllMessages(page);

    // Extract messages
    return await this.extractMessages(page, metadata);
  }

  /**
   * Extract file attachments from a message element
   *
   * Gemini attachments can appear in several forms:
   * - Images embedded in responses
   * - Custom elements may contain file references
   * - Uploaded file metadata in user queries
   *
   * This method extracts metadata without downloading the files.
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element (user-query or model-response)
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
    // Gemini renders images within custom elements
    const images = await messageElement.locator('img[src]').all();
    for (const img of images) {
      try {
        const src = await img.getAttribute('src');
        if (!src) continue;

        // Skip data URLs and small UI icons
        if (src.startsWith('data:')) continue;
        if (src.includes('icon') || src.includes('avatar')) continue;

        // Extract filename from URL or generate one
        const urlObj = new URL(src, 'https://gemini.google.com');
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

    // Extract file download links or upload indicators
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
   * Gemini Workspace Detection Strategy:
   * - Research indicates Gemini may have workspace/collaborative features
   * - Look for code execution environments or document editors
   * - Check for embedded previews or interactive elements
   *
   * Note: As of the time of this implementation, Gemini's workspace features
   * are not as well-documented as ChatGPT Canvas or Claude Artifacts.
   * This implementation provides a foundation that can be expanded as more
   * information becomes available.
   *
   * Detection approach:
   * 1. Check for code execution results or interactive widgets
   * 2. Look for embedded documents or editors
   * 3. Extract code blocks that may represent workspace content
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element (user-query or model-response)
   * @param chatId - Chat ID for organizing workspace files
   * @returns Array of workspace metadata
   */
  async extractCanvas(
    page: Page,
    messageElement: Locator,
    _chatId: string,
  ): Promise<CanvasMetadata[]> {
    const workspaces: CanvasMetadata[] = [];

    try {
      // Strategy 1: Look for code execution results
      // Gemini may display code execution output in specific containers
      const codeExecutionResults = await messageElement
        .locator('[class*="execution"], [data-code-execution]')
        .all();

      for (const result of codeExecutionResults) {
        try {
          const content = (await result.textContent()) || '';
          if (content.trim()) {
            workspaces.push({
              id: `workspace-${workspaces.length + 1}`,
              type: 'text',
              content: content.trim(),
              createdAt: new Date().toISOString(),
            });
          }
        } catch (error) {
          console.error('Failed to extract code execution result:', error);
        }
      }

      // Strategy 2: Look for code blocks that may be workspace content
      // Extract code blocks that seem like standalone documents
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

          // Only include longer code blocks (likely to be workspace content)
          if (content.length > 100) {
            workspaces.push({
              id: `workspace-${workspaces.length + 1}`,
              type,
              content: content.trim(),
              language,
              createdAt: new Date().toISOString(),
            });
          }
        } catch (error) {
          console.error('Failed to extract workspace code block:', error);
        }
      }

      // Strategy 3: Look for interactive widgets or embedded content
      // Gemini may have custom elements for interactive features
      const interactiveElements = await messageElement
        .locator('[class*="widget"], [class*="interactive"]')
        .all();

      for (const element of interactiveElements) {
        try {
          const content = (await element.textContent()) || '';
          if (content.trim()) {
            workspaces.push({
              id: `workspace-${workspaces.length + 1}`,
              type: 'interactive',
              content: content.trim(),
              createdAt: new Date().toISOString(),
            });
          }
        } catch (error) {
          console.error('Failed to extract interactive element:', error);
        }
      }
    } catch (error) {
      console.error('Error extracting workspace from Gemini message:', error);
    }

    return workspaces;
  }

  /**
   * Extract message metadata (thinking, sources, citations, tools)
   *
   * Gemini Metadata Detection Strategy:
   * - Thinking: Deep research mode shows thought process, reasoning indicators
   * - Sources: Deep research cites sources with links, grounding citations
   * - Citations: Inline numbered citations, grounding links
   * - Search queries: May be shown in deep research mode
   * - Tools: Code execution, web search, Google Workspace integration
   *
   * Detection approach:
   * 1. Look for deep research indicators
   *    - Research mode shows detailed analysis
   *    - May have "Analyzing..." or "Researching..." text
   *    - Multi-step reasoning visible
   * 2. Extract grounding citations
   *    - Gemini uses grounding to cite sources
   *    - Look for citation indicators and links
   *    - May be inline or in separate section
   * 3. Parse search queries
   *    - Deep research shows search steps
   *    - Extract query strings if visible
   * 4. Detect tool usage
   *    - Code execution indicators
   *    - Google Workspace access (if enabled)
   *    - Web search indicators
   *
   * References:
   * - Deep research: https://blog.google/products/gemini/google-gemini-deep-research/
   * - Grounding: https://ai.google.dev/gemini-api/docs/grounding
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element
   * @returns Message metadata or undefined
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

      // Check for export buttons (PDF, DOCX, Download)
      // Gemini may offer export options for research documents
      const exportFormats: Array<'pdf' | 'docx'> = [];

      // Check for PDF export button
      const pdfButtons = await messageElement
        .locator('button:has-text("PDF"), button:has-text("Export PDF"), a:has-text("PDF")')
        .all();
      if (pdfButtons.length > 0) {
        exportFormats.push('pdf');
      }

      // Check for DOCX export button
      const docxButtons = await messageElement
        .locator(
          'button:has-text("DOCX"), button:has-text("Export DOCX"), a:has-text("DOCX"), button:has-text("Word")',
        )
        .all();
      if (docxButtons.length > 0) {
        exportFormats.push('docx');
      }

      if (exportFormats.length > 0) {
        console.log(`  Found export formats: ${exportFormats.join(', ').toUpperCase()}`);
      }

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
        let content = '';

        try {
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

      // Extract search queries if available
      const queries = await extractSearchQueries(page, messageElement);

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
        exportFormats: exportFormats.length > 0 ? exportFormats : undefined,
      };
    } catch (error) {
      console.error('Error extracting deep research document from Gemini message:', error);
      return undefined;
    }
  }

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
      console.error('Error extracting metadata from Gemini message:', error);
      return undefined;
    }
  }

  /**
   * Detect and extract message edit history
   *
   * Gemini Edit Detection Strategy:
   * - Edit functionality may vary by UI version
   * - Look for edit indicators in message UI
   * - Track conversation branching from edits
   *
   * Detection approach:
   * 1. Look for edit buttons or indicators
   * 2. Check for version metadata
   * 3. Extract edit history if available
   * 4. Determine branch relationships
   *
   * Current implementation:
   * This is a stub implementation that does not detect edits yet.
   * Full implementation requires UI analysis specific to Gemini's
   * message editing interface and version history.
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
      console.error('Error detecting edits in Gemini message:', error);
      return undefined;
    }
  }
}
