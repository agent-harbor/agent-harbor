/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Claude Service Adapter
 *
 * Implements chat discovery and message extraction for Claude.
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

export class ClaudeAdapter implements IChatServiceAdapter {
  readonly config: ServiceConfig = {
    name: 'Claude',
    url: 'https://claude.ai',
    chatListUrl: 'https://claude.ai/recents',
    chatLinkSelector: 'main a[href^="/chat/"]',
    chatUrlPattern: /\/chat\/([a-zA-Z0-9-]+)/,
    messageContainerSelector: '[role="group"][aria-label="Message actions"]',
    userMessageIndicator: 'button:has-text("Edit")',
    assistantMessageIndicator: 'button:has-text("Give positive feedback")',
    titleSelector: 'button[aria-label="Conversation options"], h1',
  };

  /**
   * Navigate to chat list
   */
  async navigateToChatList(page: Page): Promise<void> {
    const listUrl = this.config.chatListUrl || this.config.url;
    console.log(`Navigating to ${listUrl}...`);
    await page.goto(listUrl, { waitUntil: 'networkidle', timeout: 60000 });
    await page.waitForTimeout(2000);
  }

  /**
   * List all chats from Claude
   */
  async listChats(page: Page): Promise<ChatMetadata[]> {
    await this.navigateToChatList(page);

    // Extract chat links from main area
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
   * Extract messages from a Claude chat
   *
   * Claude's messages are structured with "Message actions" groups containing buttons.
   * User messages have Edit button, assistant messages have feedback buttons.
   */
  async extractMessages(page: Page, _metadata: ChatMetadata): Promise<ChatMessage[]> {
    // Use page.evaluate to run JavaScript in browser context
    const messages = (await page.evaluate(`
      (() => {
        const results = [];

        // Find all message action groups
        const actionGroups = document.querySelectorAll('[role="group"][aria-label="Message actions"]');

        actionGroups.forEach((group, index) => {
          // Determine message type by checking buttons inside
          const buttons = Array.from(group.querySelectorAll('button'));
          const hasEditButton = buttons.some(b => {
            const label = b.getAttribute('aria-label') || b.textContent || '';
            return label.includes('Edit');
          });
          const hasFeedbackButton = buttons.some(b => {
            const label = b.getAttribute('aria-label') || b.textContent || '';
            return label.includes('Give positive feedback');
          });

          let role = null;
          if (hasEditButton && !hasFeedbackButton) {
            role = 'user';
          } else if (hasFeedbackButton) {
            role = 'assistant';
          }

          if (!role) return;

          // Get the parent container which holds both content and action group
          const parent = group.parentElement;
          if (!parent) return;

          // Collect text content from all child elements except the action group
          const contentParts = [];
          const children = parent.children;

          for (let i = 0; i < children.length; i++) {
            const child = children[i];
            // Skip the action group itself
            if (child === group) continue;
            // Skip elements that are likely not content (buttons, icons, etc.)
            if (child.tagName === 'BUTTON' || child.tagName === 'SVG') continue;
            // Skip hidden elements
            try {
              if (getComputedStyle(child).display === 'none') continue;
            } catch (e) {}

            const text = child.textContent ? child.textContent.trim() : '';
            if (text) {
              contentParts.push(text);
            }
          }

          if (contentParts.length > 0) {
            results.push({
              role: role,
              content: contentParts.join('\\n\\n'),
              index: index,
            });
          }
        });

        // Sort by DOM order (index) and return
        return results.sort((a, b) => a.index - b.index);
      })()
    `)) as Array<{ role: 'user' | 'assistant'; content: string; index: number }>;

    console.log(`  Found ${messages.length} messages via DOM traversal`);

    // Convert to ChatMessage format (without index)
    return messages.map(({ role, content }) => ({ role, content }));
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
   * Claude attachments can appear in several forms:
   * - Images embedded in message content
   * - File upload indicators in user messages
   * - Artifacts may reference files (handled separately in Canvas/Artifacts phase)
   *
   * This method extracts metadata without downloading the files.
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element (parent containing action group)
   * @param chatId - Chat ID for organizing attachments
   * @returns Array of attachment metadata
   */
  async extractAttachments(
    page: Page,
    messageElement: Locator,
    chatId: string,
  ): Promise<AttachmentMetadata[]> {
    const attachments: AttachmentMetadata[] = [];

    // Extract images from message
    // Claude renders images within message content
    const images = await messageElement.locator('img[src]').all();
    for (const img of images) {
      try {
        const src = await img.getAttribute('src');
        if (!src) continue;

        // Skip data URLs and small UI icons
        if (src.startsWith('data:')) continue;
        if (src.includes('icon') || src.includes('avatar')) continue;

        // Extract filename from URL or generate one
        const urlObj = new URL(src, 'https://claude.ai');
        let filename = urlObj.pathname.split('/').pop() || 'image.png';

        // Ensure filename has an extension
        if (!filename.includes('.')) {
          filename = `image-${Date.now()}.png`;
        }

        // Build relative path
        const relativePath = `attachments/${chatId}/${filename}`;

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

    // Extract file upload indicators
    // Claude shows uploaded files with specific markers or download links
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

    return attachments;
  }

  /**
   * Extract Artifacts from a message element
   *
   * Claude Artifacts Detection Strategy:
   * - Artifacts appear in a split-screen panel alongside the chat
   * - Look for artifact-specific DOM elements, classes, or data attributes
   * - Artifacts have type indicators (code, document, react, mermaid, html, svg)
   * - Interactive previews may be in iframe or shadow DOM
   *
   * Detection approach:
   * 1. Check for "View Artifact" or "Open Artifact" buttons/links
   * 2. Look for artifact panel elements (may have specific classes)
   * 3. Check for data-artifact or similar attributes
   * 4. Extract content from artifact containers
   * 5. Determine type from artifact metadata or content inspection
   *
   * Artifact types (from Claude docs):
   * - text/html: HTML with inline CSS and JS (can import from cdnjs.cloudflare.com)
   * - code: Various programming languages
   * - document: Markdown or plain text
   * - react: React JSX components
   * - mermaid: Mermaid diagrams
   * - svg: SVG graphics
   *
   * Security considerations:
   * - Artifacts run in sandboxed environment with CSP restrictions
   * - No localStorage/sessionStorage (state in JS variables only)
   * - External scripts limited to cdnjs.cloudflare.com
   *
   * References:
   * - https://support.claude.com/en/articles/9487310-what-are-artifacts-and-how-do-i-use-them
   * - https://blog.logrocket.com/implementing-claudes-artifacts-feature-ui-visualization/
   *
   * @param page - Playwright page
   * @param messageElement - Message DOM element
   * @param chatId - Chat ID for organizing artifact files
   * @returns Array of artifact metadata
   */
  async extractCanvas(
    page: Page,
    messageElement: Locator,
    _chatId: string,
  ): Promise<CanvasMetadata[]> {
    const artifacts: CanvasMetadata[] = [];

    try {
      // Strategy 1: Look for artifact indicators in message
      // Claude typically shows "View Artifact" or similar text
      const artifactButtons = await messageElement
        .locator(
          'button:has-text("Artifact"), button:has-text("View"), a:has-text("Artifact"), [data-artifact]',
        )
        .all();

      if (artifactButtons.length > 0) {
        console.log(`  Found ${artifactButtons.length} artifact indicator(s)`);
      }

      // Strategy 2: Look for artifact panel or container
      // Artifacts may be in a specific container with identifiable class/attribute
      const artifactContainers = await messageElement
        .locator('[class*="artifact"], [data-artifact-type]')
        .all();

      for (const container of artifactContainers) {
        try {
          // Extract artifact metadata
          const artifactType = (await container.getAttribute('data-artifact-type')) || 'text';
          const artifactId = (await container.getAttribute('data-artifact-id')) || undefined;
          const content = (await container.textContent()) || '';

          if (content.trim()) {
            const artifact: CanvasMetadata = {
              id: artifactId || `artifact-${artifacts.length + 1}`,
              type: artifactType,
              content: content.trim(),
              createdAt: new Date().toISOString(),
            };

            artifacts.push(artifact);
          }
        } catch (error) {
          console.error('Failed to extract artifact from container:', error);
        }
      }

      // Strategy 3: Look for code blocks that may be artifacts
      // Claude renders code in <pre><code> blocks that may be artifact content
      const codeBlocks = await messageElement.locator('pre code').all();

      for (const codeBlock of codeBlocks) {
        try {
          // Check if this code block is marked as an artifact
          // Look for parent elements with artifact indicators
          const parent = await codeBlock.evaluateHandle(el => el.closest('[data-artifact]'));
          const isArtifact = await parent.evaluate(el => el !== null);

          if (!isArtifact) {
            continue; // Skip regular code blocks
          }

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

          // Create artifact metadata
          const artifact: CanvasMetadata = {
            id: `artifact-${artifacts.length + 1}`,
            type,
            content: content.trim(),
            language,
            createdAt: new Date().toISOString(),
          };

          artifacts.push(artifact);
        } catch (error) {
          console.error('Failed to extract artifact from code block:', error);
        }
      }

      // Strategy 4: Look for interactive previews (iframe, shadow DOM)
      // Artifacts with HTML/React may render in iframe
      const artifactIframes = await messageElement
        .locator('iframe[title*="Artifact"], iframe[data-artifact]')
        .all();

      for (const iframe of artifactIframes) {
        try {
          // Extract artifact content from iframe src or data attribute
          const src = await iframe.getAttribute('src');
          const artifactData = await iframe.getAttribute('data-artifact-content');

          if (artifactData) {
            // If artifact content is in data attribute, extract it
            artifacts.push({
              id: `artifact-${artifacts.length + 1}`,
              type: 'html',
              content: artifactData,
              createdAt: new Date().toISOString(),
            });
          } else if (src) {
            console.log('  Found artifact iframe:', src);
            // Content extraction from iframe would require additional navigation
            // This is a placeholder for future enhancement
          }
        } catch (error) {
          console.error('Failed to extract artifact from iframe:', error);
        }
      }

      // Strategy 5: Look for SVG or Mermaid diagrams
      // These are common artifact types in Claude
      const svgElements = await messageElement.locator('svg[data-artifact]').all();

      for (const svg of svgElements) {
        try {
          // Extract SVG content
          const svgContent = await svg.evaluate(el => el.outerHTML);

          if (svgContent) {
            artifacts.push({
              id: `artifact-${artifacts.length + 1}`,
              type: 'svg',
              content: svgContent,
              createdAt: new Date().toISOString(),
            });
          }
        } catch (error) {
          console.error('Failed to extract SVG artifact:', error);
        }
      }

      // Strategy 6: Look for Mermaid diagrams
      // Mermaid diagrams may be in <pre class="mermaid"> or similar
      const mermaidBlocks = await messageElement.locator('pre.mermaid, .mermaid-diagram').all();

      for (const mermaid of mermaidBlocks) {
        try {
          const content = (await mermaid.textContent()) || '';

          if (content.trim()) {
            artifacts.push({
              id: `artifact-${artifacts.length + 1}`,
              type: 'mermaid',
              content: content.trim(),
              createdAt: new Date().toISOString(),
            });
          }
        } catch (error) {
          console.error('Failed to extract Mermaid artifact:', error);
        }
      }
    } catch (error) {
      console.error('Error extracting artifacts from Claude message:', error);
    }

    return artifacts;
  }

  /**
   * Extract message metadata (thinking, sources, citations, tools)
   *
   * Claude Metadata Detection Strategy:
   * - Thinking: Extended thinking mode (Claude Pro/Max), expandable sections
   * - Sources: Source links shown in responses, expandable "View sources" sections
   * - Citations: Numbered citations linking to sources
   * - Search queries: May be shown in thinking sections
   * - Tools: Analysis tool, web search capabilities
   *
   * Detection approach:
   * 1. Look for thinking/reasoning indicators
   *    - Extended thinking mode shows detailed reasoning
   *    - May have "Thinking..." or "Analyzing..." text
   *    - Expandable sections with thinking content
   * 2. Extract sources from message
   *    - Look for source links (URLs cited in response)
   *    - Check for "View sources" or "Sources" sections
   *    - May be inline or in separate expandable section
   * 3. Parse citations from content
   *    - Claude uses numbered citations
   *    - Match citations to source list
   * 4. Detect tool usage
   *    - Analysis tool indicators
   *    - Code execution (if enabled)
   *
   * References:
   * - Extended thinking: https://www.anthropic.com/news/extended-thinking
   * - Claude thinking process: https://docs.anthropic.com/en/docs/build-with-claude/thinking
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
      console.error('Error extracting metadata from Claude message:', error);
      return undefined;
    }
  }

  /**
   * Detect and extract message edit history
   *
   * Claude Edit Detection Strategy:
   * - User messages can be edited by clicking "Edit" button
   * - Edit button visible on hover
   * - Edits create new conversation branch
   * - Previous versions may still be visible in UI
   *
   * Detection approach:
   * 1. Look for "Edit" button on user messages
   * 2. Check for edit indicators or version metadata
   * 3. Extract edit history if available
   * 4. Determine parent-child relationships
   *
   * Current implementation:
   * This is a stub implementation that does not detect edits yet.
   * Full implementation requires UI analysis and may need to:
   * - Identify edit buttons and version indicators
   * - Navigate edit history
   * - Track which responses correspond to which edit
   * - Build conversation tree from edit structure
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
      // Strategy 1: Look for edit button (typically on user messages)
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
      console.error('Error detecting edits in Claude message:', error);
      return undefined;
    }
  }
}
