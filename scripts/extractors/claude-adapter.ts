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
} from '../chat-export-interfaces';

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
}
