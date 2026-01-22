/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ChatGPT adapter for browser automation.
 * Implements the ChatServiceAdapter interface for the ChatGPT web interface.
 *
 * Supported features:
 * - Login verification
 * - Model selection (GPT-4o, GPT-4o-mini, o1, o3)
 * - Web search toggle
 * - File upload
 * - Voice input
 * - Chat history management
 * - Chat export and sharing
 *
 * @see ChatGPT.status.md for the full design specification and milestones
 */

import type { Frame } from 'playwright';
import { ChatServiceAdapter, MessageRole, ChatSession } from '../base-adapter.js';
import type { Selector } from '../selector.js';
import {
  ChatFeature,
  type ModelInfo,
  type ChatMessage,
  type ChatStreamEvent,
  type SubmitOptions,
  type ListChatsOptions,
  type ChatSummary,
  type LoginStatus,
} from '../types.js';
import { chatGptSelectors, chatGptAuthSelectors, chatGptHistorySelectors } from './selectors.js';

/**
 * ChatGPT adapter for browser automation.
 * Extends ChatServiceAdapter to provide ChatGPT-specific functionality.
 *
 * This adapter automates the ChatGPT web interface at https://chatgpt.com
 * for prompt submission, response streaming, and conversation management.
 */
export class ChatGptAdapter extends ChatServiceAdapter {
  /** Unique service identifier */
  readonly serviceId = 'chatgpt';

  /** Human-readable service name */
  readonly displayName = 'ChatGPT';

  /** Primary URL for the ChatGPT web interface */
  readonly primaryUrl = 'https://chatgpt.com';

  /**
   * Features supported by ChatGPT on free tier.
   * Additional features (ExtendedThinking, DeepResearch, AgentMode, etc.)
   * are available on Plus/Pro tiers and detected dynamically.
   */
  private static readonly SUPPORTED_FEATURES = new Set<ChatFeature>([
    ChatFeature.WebSearch,
    ChatFeature.FileUpload,
    ChatFeature.VoiceInput,
    ChatFeature.ModelSelection,
    ChatFeature.ChatHistory,
    ChatFeature.ChatExport,
    ChatFeature.ChatSharing,
  ]);

  /**
   * Check if a specific feature is supported.
   *
   * @param feature - The feature to check
   * @returns True if the feature is supported
   */
  supports(feature: ChatFeature): boolean {
    return ChatGptAdapter.SUPPORTED_FEATURES.has(feature);
  }

  /**
   * Get all supported features.
   *
   * @returns Set of supported features
   */
  supportedFeatures(): Set<ChatFeature> {
    return new Set(ChatGptAdapter.SUPPORTED_FEATURES);
  }

  /**
   * Get available models on ChatGPT.
   * Returns models available to free users; Plus/Pro users may have additional models.
   *
   * @returns Array of available models
   */
  availableModels(): ModelInfo[] {
    return [
      {
        id: 'gpt-4o',
        displayName: 'GPT-4o',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'gpt-4o-mini',
        displayName: 'GPT-4o mini',
        modelFeatures: new Set<ChatFeature>(),
        requiresPaid: false,
      },
      {
        id: 'o1',
        displayName: 'o1',
        modelFeatures: new Set([ChatFeature.ExtendedThinking]),
        requiresPaid: true,
      },
      {
        id: 'o3',
        displayName: 'o3',
        modelFeatures: new Set([ChatFeature.ExtendedThinking]),
        requiresPaid: true,
      },
    ];
  }

  // ============================================================================
  // Selectors
  // ============================================================================

  inputSelector(): Selector {
    return chatGptSelectors.input;
  }

  submitSelector(): Selector {
    return chatGptSelectors.submit;
  }

  stopSelector(): Selector | null {
    return chatGptSelectors.stop;
  }

  responseContainerSelector(): Selector {
    return chatGptSelectors.responseContainer;
  }

  messageSelector(role: MessageRole): Selector {
    switch (role) {
      case MessageRole.User:
        return chatGptSelectors.userMessage;
      case MessageRole.Assistant:
        return chatGptSelectors.assistantMessage;
      case MessageRole.System:
        return chatGptSelectors.systemMessage;
    }
  }

  streamingIndicatorSelector(): Selector | null {
    return chatGptSelectors.streamingIndicator;
  }

  sidebarSelector(): Selector {
    return chatGptHistorySelectors.sidebar;
  }

  chatItemSelector(): Selector {
    return chatGptHistorySelectors.chatItem;
  }

  newChatSelector(): Selector {
    return chatGptHistorySelectors.newChat;
  }

  // ============================================================================
  // Authentication
  // ============================================================================

  /**
   * Verify the login status for ChatGPT.
   * Checks for logged-in indicators (profile button, user avatar) or
   * logged-out indicators (login button, sign up button).
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns Login status indicating authenticated, not_authenticated, or unknown
   */
  async verifyLogin(frame: Frame): Promise<LoginStatus> {
    // Check for logged-in indicators
    for (const selector of chatGptAuthSelectors.loggedIn) {
      try {
        const element = await frame.$(selector);
        if (element) {
          // Try to extract username from profile area
          const username = await this.extractUsername(frame);
          return { status: 'authenticated', username };
        }
      } catch {
        // Selector might fail, continue checking
        continue;
      }
    }

    // Check for logged-out indicators
    for (const selector of chatGptAuthSelectors.loggedOut) {
      try {
        const element = await frame.$(selector);
        if (element) {
          return { status: 'not_authenticated' };
        }
      } catch {
        // Selector might fail, continue checking
        continue;
      }
    }

    // Neither logged-in nor logged-out indicators found
    return { status: 'unknown' };
  }

  /**
   * Attempt to extract the username from the profile area.
   * This is a best-effort operation; returns undefined if username cannot be found.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns The username if found, undefined otherwise
   */
  private async extractUsername(frame: Frame): Promise<string | undefined> {
    try {
      // Try to find username in profile button or nearby elements
      // ChatGPT may show username in various places depending on UI version
      const profileButton = await frame.$('[data-testid="profile-button"]');
      if (profileButton) {
        const text = await profileButton.textContent();
        if (text && text.trim()) {
          return text.trim();
        }
      }

      // Try aria-label which may contain username
      const profileWithLabel = await frame.$('button[aria-label*="profile"]');
      if (profileWithLabel) {
        const label = await profileWithLabel.getAttribute('aria-label');
        if (label && label.includes("'s")) {
          // Extract name from "User's profile" pattern
          const match = label.match(/^([^']+)'s/);
          if (match) {
            return match[1].trim();
          }
        }
      }
    } catch {
      // Username extraction failed, return undefined
    }

    return undefined;
  }

  // ============================================================================
  // Chat Interface
  // ============================================================================

  /**
   * Submit a prompt and receive streaming events.
   *
   * This method:
   * 1. Types the prompt into the input field
   * 2. Clicks the send button
   * 3. Yields a 'started' event
   * 4. Waits for streaming to complete (stop button disappears)
   * 5. Gets the response text from the last assistant message
   * 6. Yields a 'text_delta' event with the full response
   * 7. Yields a 'completed' event
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param prompt - The text prompt to submit
   * @param options - Optional submit options (timeout, features)
   * @yields ChatStreamEvent objects as the response streams
   */
  async *submitPrompt(
    frame: Frame,
    prompt: string,
    options?: SubmitOptions,
  ): AsyncGenerator<ChatStreamEvent, void, unknown> {
    const startTime = Date.now();
    const timeout = options?.timeout ?? 120000;

    // Step 1: Type the prompt into the input field
    await this.typeIntoInput(frame, prompt);

    // Step 2: Click the send button
    await this.clickSubmit(frame);

    // Step 3: Yield 'started' event
    const startedEvent: ChatStreamEvent = {
      event: 'started',
      timestamp: new Date(),
    };
    yield startedEvent;

    // Step 4: Wait for streaming to complete (stop button disappears)
    // First, wait briefly for the stop button to appear (indicating streaming started)
    // Then wait for it to disappear (indicating streaming completed)
    await this.waitForStreamingComplete(frame, timeout);

    // Step 5: Get the response text from the last assistant message
    const lastMessage = await this.lastResponse(frame);
    const content = lastMessage?.content ?? '';

    // Calculate duration
    const durationMs = Date.now() - startTime;

    // Step 6: Yield 'text_delta' event with the full response
    if (content) {
      const textDeltaEvent: ChatStreamEvent = {
        event: 'text_delta',
        content,
      };
      yield textDeltaEvent;
    }

    // Step 7: Yield 'completed' event
    const completedEvent: ChatStreamEvent = {
      event: 'completed',
      durationMs,
    };
    yield completedEvent;
  }

  /**
   * Check if a response is currently being generated.
   *
   * Checks for the presence of the stop button, which is only visible
   * during active response generation/streaming.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns True if streaming is in progress (stop button visible)
   */
  async isStreaming(frame: Frame): Promise<boolean> {
    const stopSelectorObj = this.stopSelector();
    if (!stopSelectorObj) {
      return false;
    }

    // Cast to SelectorBuilder to access findOn method
    const builder = stopSelectorObj as import('../selector.js').SelectorBuilder;
    const stopButton = await builder.findOn(frame);

    if (!stopButton) {
      return false;
    }

    // Check if the stop button is visible (not hidden via display:none or similar)
    const isVisible = await stopButton.isVisible();
    return isVisible;
  }

  /**
   * Stop the current generation.
   *
   * Clicks the stop button if it is visible, which cancels the ongoing
   * response generation.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   */
  async stopGeneration(frame: Frame): Promise<void> {
    const stopSelectorObj = this.stopSelector();
    if (!stopSelectorObj) {
      return;
    }

    // Cast to SelectorBuilder to access findOn method
    const builder = stopSelectorObj as import('../selector.js').SelectorBuilder;
    const stopButton = await builder.findOn(frame);

    if (stopButton) {
      const isVisible = await stopButton.isVisible();
      if (isVisible) {
        await stopButton.click();
      }
    }
  }

  /**
   * Get all messages visible in the current chat.
   *
   * Extracts messages from the page by:
   * 1. Finding all elements with data-message-author-role attribute
   * 2. Extracting the role (user, assistant, system) from the attribute
   * 3. Extracting the text content as the message body
   * 4. Optionally extracting message ID from data-message-id attribute
   *
   * Messages are returned in document order (top to bottom).
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns Array of ChatMessage objects in conversation order
   */
  async enumerateMessages(frame: Frame): Promise<ChatMessage[]> {
    // Find all message elements with the data-message-author-role attribute
    // This selector matches user, assistant, and system messages
    const messageElements = await frame.$$('[data-message-author-role]');

    const messages: ChatMessage[] = [];

    for (const element of messageElements) {
      // Extract the role from the data-message-author-role attribute
      const roleAttr = await element.getAttribute('data-message-author-role');
      if (!roleAttr) {
        continue;
      }

      // Map the role string to MessageRole enum
      let role: MessageRole;
      switch (roleAttr) {
        case 'user':
          role = MessageRole.User;
          break;
        case 'assistant':
          role = MessageRole.Assistant;
          break;
        case 'system':
          role = MessageRole.System;
          break;
        default:
          // Skip unknown roles
          continue;
      }

      // Extract the message content from the element's text content
      const content = (await element.textContent())?.trim() ?? '';

      // Extract the message ID if available (from data-message-id attribute)
      const id = (await element.getAttribute('data-message-id')) ?? undefined;

      messages.push({
        role,
        content,
        id,
      });
    }

    return messages;
  }

  // ============================================================================
  // Chat History
  // ============================================================================

  /**
   * List available chat sessions from the sidebar.
   *
   * Extracts chat history from the sidebar by:
   * 1. Waiting for the sidebar to be visible
   * 2. Finding all chat items using the chatItem selector
   * 3. Extracting id, title, and url from each chat item
   *
   * The chat ID is extracted from the href attribute, which follows
   * the pattern `/c/{uuid}` for ChatGPT conversations.
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @param options - Optional listing options (limit, etc.)
   * @returns Array of ChatSummary objects representing available chats
   */
  async listChats(frame: Frame, options?: ListChatsOptions): Promise<ChatSummary[]> {
    // Get the chat item selector (which is a SelectorBuilder that can find all elements)
    const chatItemSelectorObj = this.chatItemSelector();

    // Find all chat items in the sidebar
    // The selector returns elements matching 'a[href^="/c/"]' or '[data-testid="conversation-item"]'
    const chatElements = await (
      chatItemSelectorObj as import('../selector.js').SelectorBuilder
    ).findAllOn(frame);

    const chats: ChatSummary[] = [];

    for (const element of chatElements) {
      // Extract href attribute to get the chat URL and ID
      const href = await element.getAttribute('href');

      // Extract chat ID from href (format: /c/{uuid})
      let id: string | undefined;
      if (href) {
        // Match the chat ID from the URL path
        const match = href.match(/\/c\/([^/?#]+)/);
        if (match) {
          id = match[1];
        }
      }

      // Skip items without a valid chat ID
      if (!id) {
        continue;
      }

      // Extract the title from the text content of the element
      const title = await element.textContent();

      // Build the full URL from the href
      // For the mock server, use relative URL; for real ChatGPT, it would be full URL
      const url = href ?? undefined;

      chats.push({
        id,
        title: title?.trim() || undefined,
        url,
      });
    }

    // Apply limit if specified in options
    if (options?.limit !== undefined && options.limit >= 0) {
      return chats.slice(0, options.limit);
    }

    return chats;
  }

  /**
   * Load a specific chat by ID.
   *
   * Loads a chat conversation by:
   * 1. Navigating to the chat URL at /c/{chatId}
   * 2. Waiting for the page to load
   * 3. Waiting for messages to be visible in the DOM
   * 4. Enumerating all messages in the chat
   * 5. Creating and returning a ChatSession with the loaded messages
   *
   * @param frame - The Playwright Frame to navigate
   * @param chatId - The unique identifier for the chat to load
   * @returns A ChatSession containing the loaded messages
   */
  async loadChat(frame: Frame, chatId: string): Promise<ChatSession> {
    // Construct the chat URL using the base URL pattern
    // ChatGPT uses the format: https://chatgpt.com/c/{chatId}
    // For testing with mock server, we use relative URL which gets resolved
    // relative to the current page's base URL
    const chatUrl = `/c/${chatId}`;

    // Navigate to the chat URL
    await frame.goto(chatUrl, { waitUntil: 'domcontentloaded' });

    // Wait for messages to load in the DOM
    // Try to wait for at least one message element to appear
    // This ensures the chat content has been rendered
    try {
      await frame.waitForSelector('[data-message-author-role]', {
        state: 'attached',
        timeout: 10000,
      });
    } catch {
      // If no messages found within timeout, the chat might be empty
      // This is valid - new chats have no messages
    }

    // Enumerate all messages in the chat
    const messages = await this.enumerateMessages(frame);

    // Extract the chat title from the page if available
    // Try to find the title from the document title or a heading element
    let title: string | null = null;
    try {
      // Try to get the document title (usually "Chat Title | ChatGPT")
      const pageTitle = await frame.title();
      if (pageTitle && !pageTitle.includes('ChatGPT')) {
        // If the page title doesn't just say "ChatGPT", use it
        title = pageTitle.replace(' | ChatGPT', '').trim();
      } else if (pageTitle && pageTitle.includes(' - ')) {
        // Some formats use "Chat Title - ChatGPT"
        title = pageTitle.split(' - ')[0].trim();
      }
    } catch {
      // Title extraction failed, leave as null
    }

    // Get the current URL to store in the session
    const currentUrl = frame.url();

    // Create and return a ChatSession with the loaded data
    return new ChatSession(chatId, title, this.serviceId, currentUrl, messages, this, frame);
  }

  /**
   * Create a new chat session.
   *
   * Creates a new chat by:
   * 1. Clicking the new chat button in the sidebar
   * 2. Waiting for the chat interface to reset (URL changes to / or messages clear)
   * 3. Verifying the input field is empty and ready for typing
   * 4. Returning a new ChatSession with empty messages
   *
   * @param frame - The Playwright Frame containing the ChatGPT UI
   * @returns A new ChatSession with no messages
   * @throws ChatError with code 'ElementNotFound' if new chat button cannot be found
   */
  async newChat(frame: Frame): Promise<ChatSession> {
    // Get the new chat selector (SelectorBuilder)
    const newChatSelectorObj = this.newChatSelector() as import('../selector.js').SelectorBuilder;

    // Click the new chat button - this will navigate to a new chat
    const newChatButton = await newChatSelectorObj.waitOn(frame, { timeout: 10000 });
    await newChatButton.click();

    // Wait for the URL to change to / or for the page to load
    // ChatGPT navigates to the root URL when creating a new chat
    // Wait a brief moment for navigation to start
    await frame.page()?.waitForTimeout(500);

    // Wait for the input field to be available - this indicates the chat interface is ready
    const inputSelectorObj = this.inputSelector() as import('../selector.js').SelectorBuilder;
    const inputElement = await inputSelectorObj.waitOn(frame, { timeout: 10000 });

    // Verify the input is empty (clear it if needed for a fresh state)
    // Use string function evaluation to avoid TypeScript DOM type issues
    // The evaluate function runs in browser context where DOM types are available
    const inputValue = await inputElement.evaluate(
      /* istanbul ignore next */
      // eslint-disable-next-line @typescript-eslint/no-explicit-any
      (el: any) => ('value' in el ? el.value : (el.textContent ?? '')),
    );

    // If there's content in the input, clear it for a fresh start
    if (inputValue.trim()) {
      await inputElement.evaluate(
        /* istanbul ignore next */
        // eslint-disable-next-line @typescript-eslint/no-explicit-any
        (el: any) => {
          if ('value' in el) {
            el.value = '';
          } else {
            el.textContent = '';
          }
        },
      );
    }

    // Get the current URL
    const currentUrl = frame.url();

    // Generate a unique ID for the new chat
    // For a fresh chat, we use a timestamp-based ID since no server-side ID exists yet
    // The ID will be updated if/when the user sends a message and the server assigns a real ID
    const newChatId = `new-chat-${Date.now()}`;

    // Create and return a ChatSession with no messages
    // The session has no messages since it's a fresh chat
    return new ChatSession(
      newChatId,
      null, // No title for a new chat
      this.serviceId,
      currentUrl,
      [], // Empty messages array
      this,
      frame,
    );
  }
}

// Re-export selectors for direct access
export {
  chatGptSelectors,
  chatGptAuthSelectors,
  chatGptHistorySelectors,
  chatGptFeatureSelectors,
} from './selectors.js';
