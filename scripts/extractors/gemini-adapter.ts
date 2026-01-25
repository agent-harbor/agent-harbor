/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Gemini Service Adapter
 *
 * Implements chat discovery and message extraction for Gemini.
 */

import type { Page } from 'playwright';
import type {
  IChatServiceAdapter,
  ServiceConfig,
  ChatMetadata,
  ChatMessage,
} from '../chat-export-interfaces';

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
      } catch (error) {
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
  async extractMessages(page: Page, metadata: ChatMetadata): Promise<ChatMessage[]> {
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
}
