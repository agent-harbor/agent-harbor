/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * ChatGPT Service Adapter
 *
 * Implements chat discovery and message extraction for ChatGPT.
 */

import type { Page } from 'playwright';
import type {
  IChatServiceAdapter,
  ServiceConfig,
  ChatMetadata,
  ChatMessage,
} from '../chat-export-interfaces';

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
      } catch (error) {
        // Skip invalid links
      }
    }

    return chats;
  }

  /**
   * Extract messages from a ChatGPT chat
   */
  async extractMessages(page: Page, metadata: ChatMetadata): Promise<ChatMessage[]> {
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
}
