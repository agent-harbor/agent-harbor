/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Grok Service Adapter
 *
 * Implements chat discovery and message extraction for Grok.
 */

import type { Page } from 'playwright';
import type {
  IChatServiceAdapter,
  ServiceConfig,
  ChatMetadata,
  ChatMessage,
} from '../chat-export-interfaces';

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
}
