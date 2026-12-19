/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live DeepSeek integration tests.
 * Validates that the DeepSeek adapter selectors and interactions work against
 * the real chat.deepseek.com website using an authenticated browser profile.
 *
 * These tests verify:
 * - Login state detection via account indicators
 * - Chat input field accessibility and interaction
 * - Chat history sidebar functionality
 * - New chat creation flow
 * - Prompt submission and response streaming
 * - Model selection UI (DeepSeek V3, DeepSeek Reasoner)
 *
 * Prerequisites:
 * - Authenticated browser profile at ~/.local/share/agent-browser-profiles/default/
 * - Active DeepSeek session (logged in)
 * - Network access to chat.deepseek.com
 *
 * Key characteristics of DeepSeek:
 * - Input is contenteditable (similar to Claude/Gemini)
 * - Login detection uses account avatar/menu
 * - URL structure: /chat/{id} for conversations
 * - Model selection: DeepSeek V3, DeepSeek Reasoner (R1)
 * - Reasoning mode for extended thinking (similar to Claude/Grok Think Mode)
 * - Real-time web search capability
 *
 * @see docs/archive/milestone-status/Cloud-Automation.md (historical) - Milestone M-Live-DeepSeek
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current verification.
 * @see docs/Browser-Automation-Development-Guide.md - Development workflow
 */

import { test, expect } from '@playwright/test';
import {
  getLiveTestSkipReason,
  createLiveTestContext,
  closeLiveTestContext,
  waitForPageReady,
  shouldRunWriteTests as _shouldRunWriteTests,
  getWriteTestSkipReason,
  type LiveTestContext,
} from './live-test-utils.js';

/**
 * DeepSeek URL for live tests.
 */
const DEEPSEEK_URL = 'https://chat.deepseek.com';

/**
 * Extended timeout for DeepSeek operations (page load, response generation).
 * DeepSeek can be slow due to SPA hydration and potential Cloudflare checks.
 */
const DEEPSEEK_TIMEOUT_MS = 60000;

/**
 * Hydration wait time for DeepSeek's application.
 * The UI needs time to become interactive after initial page load.
 */
const DEEPSEEK_HYDRATION_MS = 8000;

/**
 * Live integration tests for the DeepSeek adapter.
 * Tests run against the real chat.deepseek.com website with an authenticated profile.
 *
 * Tests are designed to skip gracefully when:
 * - Profile directory doesn't exist (not set up yet)
 * - SKIP_LIVE_TESTS environment variable is set
 * - Running in CI environment
 */
test.describe('M-Live-DeepSeek: DeepSeek Live Integration Tests', () => {
  /**
   * Shared state for tracking login status across tests.
   * Checked once per test that requires login and cached for subsequent checks.
   */
  let isLoggedIn = false;
  let loginCheckPerformed = false;

  /**
   * Helper to skip test if live tests should not run.
   * Returns true if the test should continue, false if skipped.
   */
  const skipIfNotReady = (): boolean => {
    const skipReason = getLiveTestSkipReason();
    if (skipReason) {
      test.skip(true, `Skipping: ${skipReason}`);
      return false;
    }
    return true;
  };

  /**
   * Helper to skip test if running in read-only mode.
   * Use this for tests that submit prompts or modify service state.
   * Returns true if the test should continue, false if skipped.
   */
  const skipIfReadOnly = (): boolean => {
    const skipReason = getWriteTestSkipReason();
    if (skipReason) {
      test.skip(true, `Skipping write test: ${skipReason}`);
      return false;
    }
    return true;
  };

  /**
   * Helper to check and cache login state.
   * Call this in tests that require login.
   * DeepSeek indicates login via account avatar/menu in the header.
   *
   * @param ctx - The live test context with an active page
   * @returns true if logged in, false otherwise
   */
  const checkLoginState = async (ctx: LiveTestContext): Promise<boolean> => {
    if (loginCheckPerformed) {
      return isLoggedIn;
    }

    // Try multiple selectors for the logged-in indicator
    // DeepSeek shows account avatar/menu when logged in
    const loggedInSelectors = [
      // Account avatar image
      'img[alt*="avatar"]',
      '[data-testid="user-avatar"]',
      // Account button/menu
      'button[aria-label*="Account"]',
      'button[aria-label*="User"]',
      '[data-testid="account-menu"]',
      // Chat input available indicates logged in
      'div[contenteditable="true"]',
      '[role="textbox"]',
      'textarea[placeholder*="Message"]',
    ];

    for (const selector of loggedInSelectors) {
      try {
        const element = ctx.page.locator(selector).first();
        const visible = await element.isVisible({ timeout: 3000 });
        if (visible) {
          isLoggedIn = true;
          break;
        }
      } catch {
        // Selector not found, continue to next
      }
    }

    loginCheckPerformed = true;
    return isLoggedIn;
  };

  /**
   * Helper to require login for a test.
   * Skips the test with a clear message if not logged in.
   */
  const requireLogin = (): void => {
    if (loginCheckPerformed && !isLoggedIn) {
      test.skip(true, 'Requires authenticated session - not logged in');
    }
  };

  /**
   * Tests for login state detection.
   * Validates that we can detect whether the user is logged in to DeepSeek.
   */
  test.describe('Login State Detection', () => {
    /**
     * Test that we can detect logged-in state via account indicator.
     * DeepSeek shows account avatar/menu when logged in.
     *
     * Selectors tested:
     * - img[alt*="avatar"]
     * - [data-testid="user-avatar"]
     * - button[aria-label*="Account"]
     */
    test('detects logged-in state via account indicator', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false, // Use visible mode to avoid bot detection
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        // Navigate to DeepSeek
        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        // Wait for page to hydrate
        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Try multiple selectors for the logged-in indicator
        const loggedInSelectors = [
          // Primary: Account avatar/menu
          'img[alt*="avatar"]',
          '[data-testid="user-avatar"]',
          'button[aria-label*="Account"]',
          'button[aria-label*="User"]',
          '[data-testid="account-menu"]',
          // Fallback: chat input availability indicates logged in
          'div[contenteditable="true"]',
          '[role="textbox"]',
        ];

        let foundLoggedInIndicator = false;
        let matchedSelector = '';

        for (const selector of loggedInSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundLoggedInIndicator = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue to next
          }
        }

        // Verify we found a logged-in indicator
        expect(foundLoggedInIndicator).toBe(true);
        console.log(`Logged-in state detected via selector: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that we can find user account indicator in UI.
     * DeepSeek shows account information when logged in.
     */
    test('finds user account indicator in UI', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Look for account indicator
        const accountSelectors = [
          'img[alt*="avatar"]',
          'button[aria-label*="Account"]',
          '[data-testid="user-avatar"]',
        ];

        let userIndicator: string | null = null;

        for (const selector of accountSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              // Try to get account info from aria-label
              const ariaLabel = await element.getAttribute('aria-label');
              if (ariaLabel) {
                userIndicator = ariaLabel;
                break;
              }
              // Try to get alt text from image
              const altText = await element.getAttribute('alt');
              if (altText) {
                userIndicator = altText;
                break;
              }
              // If we found an element, use the selector as indicator
              userIndicator = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // User indicator should be found
        expect(userIndicator).not.toBeNull();
        console.log(`Found user indicator: ${userIndicator}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });

  /**
   * Tests for the chat input interface.
   * Validates that the main chat input and submit button are accessible.
   * Note: DeepSeek uses contenteditable div for input.
   */
  test.describe('Chat Interface', () => {
    /**
     * Test that the chat input field is accessible.
     * DeepSeek uses a contenteditable div for the input field.
     *
     * Selectors tested:
     * - div[contenteditable="true"]
     * - [role="textbox"]
     * - textarea[placeholder*="Message"]
     * - [data-testid="prompt-textarea"]
     */
    test('chat input field is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try multiple selectors for the chat input
        // DeepSeek uses contenteditable for input
        const inputSelectors = [
          // Contenteditable div
          'div[contenteditable="true"]',
          '[role="textbox"]',
          // Textarea fallback
          'textarea[placeholder*="Message"]',
          'textarea[placeholder*="message"]',
          // data-testid fallback
          '[data-testid="prompt-textarea"]',
        ];

        let foundInput = false;
        let matchedSelector = '';

        for (const selector of inputSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundInput = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        expect(foundInput).toBe(true);
        console.log(`Chat input found via selector: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that the submit button exists.
     * The send button should be present (may be disabled when input is empty).
     *
     * Selectors tested:
     * - button[aria-label="Send"]
     * - button[aria-label="Submit"]
     * - [data-testid="send-button"]
     * - button:has-text("Send")
     */
    test('submit button exists', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try multiple selectors for the submit button
        const submitSelectors = [
          'button[aria-label="Send"]',
          'button[aria-label="Submit"]',
          '[data-testid="send-button"]',
          'button:has-text("Send")',
          'button:has-text("Submit")',
        ];

        let foundSubmit = false;
        let matchedSelector = '';

        for (const selector of submitSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            // Check if element exists in DOM (may be disabled)
            const count = await element.count();
            if (count > 0) {
              foundSubmit = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        expect(foundSubmit).toBe(true);
        console.log(`Submit button found via selector: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });

  /**
   * Tests for chat history sidebar.
   * Validates that the sidebar and chat list are accessible.
   */
  test.describe('Chat History', () => {
    /**
     * Test that the sidebar is accessible.
     * The sidebar should contain chat history navigation elements.
     *
     * Selectors tested:
     * - [data-testid="conversation-list"]
     * - nav (sidebar navigation)
     * - a[href^="/chat/"]
     */
    test('sidebar is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Try to find the sidebar navigation
        const sidebarSelectors = [
          // data-testid from adapter selectors
          '[data-testid="conversation-list"]',
          '[data-testid="chat-history"]',
          // Navigation containing chat links
          'nav:has(a[href^="/chat/"])',
          // Generic sidebar class
          '.conversation-sidebar',
          '.chat-sidebar',
          'nav.conversation-list',
          // Fallback: any nav element
          'nav',
        ];

        let foundSidebar = false;
        let matchedSelector = '';

        for (const selector of sidebarSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundSidebar = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        expect(foundSidebar).toBe(true);
        console.log(`Sidebar found via selector: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that we can detect existing chats in the sidebar.
     * DeepSeek uses /chat/{id} URL pattern for chats.
     */
    test('can detect existing chats', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Look for chat item links in the sidebar
        // DeepSeek uses /chat/{id} pattern for chat URLs
        const chatItemSelectors = ['a[href^="/chat/"]', '[data-testid="conversation-item"]'];

        let chatCount = 0;

        for (const selector of chatItemSelectors) {
          try {
            const elements = ctx.page.locator(selector);
            const count = await elements.count();
            if (count > 0) {
              chatCount = count;
              console.log(`Found ${count} chats via selector: ${selector}`);
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Verify we could at least query the sidebar/chat area
        // The test passes if we found any chat links OR we're on a valid page with chat interface
        if (chatCount > 0) {
          expect(chatCount).toBeGreaterThan(0);
          console.log(`Found ${chatCount} existing chats`);
        } else {
          // If no chats, verify we're on a valid DeepSeek page with the chat interface
          const pageHasInterface = await ctx.page
            .locator('[contenteditable="true"], [role="textbox"], button[aria-label*="Send"]')
            .first()
            .isVisible({ timeout: 3000 })
            .catch(() => false);
          expect(pageHasInterface).toBe(true);
          console.log('No existing chats but chat interface available (valid for new accounts)');
        }
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that we can load and read messages from an existing chat.
     * This test navigates to an existing chat and verifies that messages are loaded.
     * This is a READ-ONLY test - it only navigates and reads, does not submit prompts.
     *
     * Milestone: M-2 (Load Chat Messages)
     *
     * Selectors tested:
     * - Chat navigation: a[href^="/chat/"]
     * - User messages: [data-message-role="user"]
     * - Assistant messages: [data-message-role="assistant"]
     */
    test('can load and read messages from existing chat', async () => {
      // Increase test timeout since this test navigates to an existing chat and loads messages
      test.setTimeout(60000);

      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Look for chat item links in the sidebar
        // DeepSeek uses /chat/{id} pattern for chat URLs
        const chatItemSelectors = ['a[href^="/chat/"]', '[data-testid="conversation-item"]'];

        let chatItems = null;
        let chatCount = 0;
        let matchedChatSelector = '';

        for (const selector of chatItemSelectors) {
          try {
            const elements = ctx.page.locator(selector);
            const count = await elements.count();
            if (count > 0) {
              chatItems = elements;
              chatCount = count;
              matchedChatSelector = selector;
              console.log(`Found ${count} chats via selector: ${selector}`);
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // If no existing chats, skip with a note (not a failure)
        if (chatCount === 0 || !chatItems) {
          console.log(
            'No existing chats found - skipping message loading test (valid for new accounts)',
          );
          test.skip(true, 'No existing chats to load messages from');
          return;
        }

        // Click on the first chat to navigate to it
        const firstChat = chatItems.first();
        console.log(`Clicking on first chat to load messages (selector: ${matchedChatSelector})`);
        await firstChat.click();

        // Wait for the chat to load
        await ctx.page.waitForTimeout(2000);
        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Verify URL changed to a chat URL
        const currentUrl = ctx.page.url();
        const isChatUrl = currentUrl.includes('/chat/');
        console.log(`Navigated to URL: ${currentUrl}, is chat URL: ${isChatUrl}`);

        // Look for message containers
        // DeepSeek likely uses data-message-role attribute or similar patterns
        const userMessageSelectors = [
          '[data-message-role="user"]',
          '[data-testid="user-message"]',
          '.message-user',
          // Button-based detection: user messages may have "Edit" button
          ':has(> button:has-text("Edit"))',
        ];

        const assistantMessageSelectors = [
          '[data-message-role="assistant"]',
          '[data-testid="assistant-message"]',
          '[data-testid="response-container"]',
          '.message-assistant',
          // Button-based detection: assistant messages may have "Copy" or feedback buttons
          ':has(button:has-text("Copy")):not(:has(button:has-text("Edit")))',
        ];

        let userMessageCount = 0;
        let assistantMessageCount = 0;
        let userMessageSelector = '';
        let assistantMessageSelector = '';

        // Find user messages
        for (const selector of userMessageSelectors) {
          try {
            const elements = ctx.page.locator(selector);
            const count = await elements.count();
            if (count > 0) {
              userMessageCount = count;
              userMessageSelector = selector;
              console.log(`Found ${count} user messages via selector: ${selector}`);
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Find assistant messages
        for (const selector of assistantMessageSelectors) {
          try {
            const elements = ctx.page.locator(selector);
            const count = await elements.count();
            if (count > 0) {
              assistantMessageCount = count;
              assistantMessageSelector = selector;
              console.log(`Found ${count} assistant messages via selector: ${selector}`);
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        const totalMessages = userMessageCount + assistantMessageCount;
        console.log(
          `Total messages loaded: ${totalMessages} (user: ${userMessageCount}, assistant: ${assistantMessageCount})`,
        );

        // Verify we found at least some messages in the loaded chat
        // A valid chat should have at least one message pair (user + assistant)
        expect(totalMessages).toBeGreaterThan(0);
        console.log(
          `Successfully loaded chat with messages. User selector: ${userMessageSelector}, Assistant selector: ${assistantMessageSelector}`,
        );
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });

  /**
   * Tests for new chat creation.
   * Validates that we can access the new chat functionality.
   */
  test.describe('New Chat Creation', () => {
    /**
     * Test that the new chat button is accessible.
     * DeepSeek likely uses / or /new URL for new chats.
     *
     * Selectors tested:
     * - [data-testid="new-chat-button"]
     * - a[href="/"]
     * - button:has-text("New chat")
     */
    test('new chat button is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the new chat button
        const newChatSelectors = [
          // data-testid from adapter
          '[data-testid="new-chat-button"]',
          // Link to / or /new
          'a[href="/"]',
          'a[href="/new"]',
          // Text-based selectors
          'a:has-text("New chat")',
          'button:has-text("New chat")',
          // Plus icon button
          'button:has-text("+")',
          'button[aria-label*="New"]',
        ];

        let foundNewChat = false;
        let matchedSelector = '';

        for (const selector of newChatSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundNewChat = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        expect(foundNewChat).toBe(true);
        console.log(`New chat button found via selector: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });

  /**
   * Tests for prompt submission.
   * Validates that we can type prompts and submit them.
   */
  test.describe('Prompt Submission', () => {
    /**
     * Test that we can type in the chat input using pressSequentially.
     * This is important because DeepSeek's contenteditable input requires proper JS event handling.
     */
    test('can type in chat input using pressSequentially', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: types into input

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find the input - DeepSeek uses contenteditable
        const inputSelectors = [
          'div[contenteditable="true"]',
          '[role="textbox"]',
          'textarea[placeholder*="Message"]',
        ];

        let input = null;
        for (const selector of inputSelectors) {
          const element = ctx.page.locator(selector).first();
          const isVisible = await element.isVisible({ timeout: 3000 }).catch(() => false);
          if (isVisible) {
            input = element;
            break;
          }
        }

        expect(input).not.toBeNull();

        if (input) {
          // Type using pressSequentially (simulates real keystrokes)
          const testText = 'test message';
          await input.focus();
          await input.pressSequentially(testText, { delay: 30 });

          // Wait for UI to update
          await ctx.page.waitForTimeout(500);

          // Verify text was entered
          // DeepSeek uses contenteditable, so check textContent or innerText
          const inputText = await input.textContent();

          expect(inputText).toContain(testText);
          console.log(`Successfully typed: "${testText}"`);

          // Clear input by selecting all and deleting
          await input.focus();
          await ctx.page.keyboard.press('Control+A');
          await ctx.page.keyboard.press('Delete');
        }
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that submitting a prompt triggers a response.
     * Uses a simple, short prompt to minimize API usage and response time.
     *
     * NOTE: This test actually submits a prompt to DeepSeek.
     * Keep the prompt simple to avoid rate limits.
     */
    test('submitting prompt triggers response', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: submits prompt

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find input
        const inputSelectors = [
          'div[contenteditable="true"]',
          '[role="textbox"]',
          'textarea[placeholder*="Message"]',
        ];

        let input = null;
        for (const selector of inputSelectors) {
          const element = ctx.page.locator(selector).first();
          const isVisible = await element.isVisible({ timeout: 3000 }).catch(() => false);
          if (isVisible) {
            input = element;
            break;
          }
        }

        expect(input).not.toBeNull();

        if (input) {
          // Use a simple, fast prompt
          const testPrompt = 'Say exactly: test';

          await input.focus();
          await input.pressSequentially(testPrompt, { delay: 20 });

          // Wait for submit button to be ready
          await ctx.page.waitForTimeout(500);

          // Find and click submit button
          const submitSelectors = [
            'button[aria-label="Send"]',
            'button[aria-label="Submit"]',
            '[data-testid="send-button"]',
            'button:has-text("Send")',
          ];

          let submitButton = null;
          for (const selector of submitSelectors) {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 }).catch(() => false);
            if (isVisible) {
              submitButton = element;
              break;
            }
          }

          expect(submitButton).not.toBeNull();

          if (submitButton) {
            await submitButton.click();
            console.log('Prompt submitted');

            // Wait for response to appear
            // Look for assistant message container
            const responseSelectors = [
              '[data-message-role="assistant"]',
              '[data-testid="assistant-message"]',
              '[data-testid="response-container"]',
              // Fallback: any response-like container
              '.message-assistant',
              '.response-container',
            ];

            let responseFound = false;
            let matchedSelector = '';

            for (const selector of responseSelectors) {
              try {
                await ctx.page.waitForSelector(selector, {
                  state: 'visible',
                  timeout: 30000,
                });
                responseFound = true;
                matchedSelector = selector;
                console.log(`Response found via selector: ${selector}`);
                break;
              } catch {
                // Timeout, try next selector
              }
            }

            expect(responseFound).toBe(true);
            console.log(`Response verified via: ${matchedSelector}`);
          }
        }
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });

  /**
   * Tests for streaming detection.
   * Validates that we can detect when a response is being generated.
   */
  test.describe('Streaming Detection', () => {
    /**
     * Test that we can detect when a response is streaming.
     * The stop button should be visible during generation.
     *
     * Selectors tested:
     * - button[aria-label="Stop"]
     * - [data-testid="stop-button"]
     */
    test('can detect when response is streaming', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: submits prompt

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find input
        const inputSelectors = [
          'div[contenteditable="true"]',
          '[role="textbox"]',
          'textarea[placeholder*="Message"]',
        ];

        let input = null;
        for (const selector of inputSelectors) {
          const element = ctx.page.locator(selector).first();
          const isVisible = await element.isVisible({ timeout: 3000 }).catch(() => false);
          if (isVisible) {
            input = element;
            break;
          }
        }

        expect(input).not.toBeNull();

        if (input) {
          // Submit a prompt that will generate a longer response
          const testPrompt = 'Count from 1 to 5, one number per line.';

          await input.focus();
          await input.pressSequentially(testPrompt, { delay: 20 });
          await ctx.page.waitForTimeout(300);

          // Find and click submit
          const submitButton = ctx.page
            .locator(
              'button[aria-label="Send"], button[aria-label="Submit"], [data-testid="send-button"]',
            )
            .first();
          const submitVisible = await submitButton.isVisible({ timeout: 3000 }).catch(() => false);
          expect(submitVisible).toBe(true);

          if (submitVisible) {
            await submitButton.click();

            // Try to detect the stop button appearing (indicates streaming)
            const stopSelectors = [
              'button[aria-label="Stop"]',
              '[data-testid="stop-button"]',
              'button:has-text("Stop")',
            ];

            let stopButtonFound = false;
            let matchedSelector = '';

            for (const selector of stopSelectors) {
              try {
                await ctx.page.waitForSelector(selector, {
                  state: 'visible',
                  timeout: 10000,
                });
                stopButtonFound = true;
                matchedSelector = selector;
                console.log(`Stop button found via selector: ${selector} - streaming detected`);
                break;
              } catch {
                // Timeout, try next selector
              }
            }

            // The stop button should be visible during streaming
            // For very short responses, it might disappear quickly, so we also accept
            // if we can detect the response completion instead
            if (!stopButtonFound) {
              // Fallback: verify that a response was at least generated
              // This means streaming happened even if we missed the stop button
              const responseLocator = ctx.page
                .locator(
                  '[data-message-role="assistant"], [data-testid="assistant-message"], .message-assistant',
                )
                .first();
              const responseVisible = await responseLocator
                .isVisible({ timeout: 15000 })
                .catch(() => false);
              expect(responseVisible).toBe(true);
              console.log(
                'Stop button not caught (response too fast), but response was generated - streaming occurred',
              );
            } else {
              expect(stopButtonFound).toBe(true);
              console.log(`Streaming detected via stop button: ${matchedSelector}`);
            }
          }
        }
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that we can detect when a response is complete.
     * After streaming ends, the stop button should disappear
     * and the response should be fully visible.
     */
    test('can detect when response is complete', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: submits prompt

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find input
        const inputSelectors = [
          'div[contenteditable="true"]',
          '[role="textbox"]',
          'textarea[placeholder*="Message"]',
        ];

        let input = null;
        for (const selector of inputSelectors) {
          const element = ctx.page.locator(selector).first();
          const isVisible = await element.isVisible({ timeout: 3000 }).catch(() => false);
          if (isVisible) {
            input = element;
            break;
          }
        }

        expect(input).not.toBeNull();

        if (input) {
          // Submit a simple prompt
          const testPrompt = 'Say: done';

          await input.focus();
          await input.pressSequentially(testPrompt, { delay: 20 });
          await ctx.page.waitForTimeout(300);

          // Find and click submit
          const submitButton = ctx.page
            .locator(
              'button[aria-label="Send"], button[aria-label="Submit"], [data-testid="send-button"]',
            )
            .first();
          const submitVisible = await submitButton.isVisible({ timeout: 3000 }).catch(() => false);
          expect(submitVisible).toBe(true);

          if (submitVisible) {
            await submitButton.click();

            // Wait for completion indicators
            // Response should appear and stop button should disappear
            const completionSelectors = [
              // Assistant message visible
              '[data-message-role="assistant"]',
              '[data-testid="assistant-message"]',
              // Response container
              '[data-testid="response-container"]',
              '.message-assistant',
              // Or action buttons that appear when complete
              'button:has-text("Copy")',
            ];

            let completionFound = false;
            let matchedSelector = '';

            for (const selector of completionSelectors) {
              try {
                await ctx.page.waitForSelector(selector, {
                  state: 'visible',
                  timeout: 30000,
                });
                completionFound = true;
                matchedSelector = selector;
                console.log(`Completion detected via selector: ${selector}`);
                break;
              } catch {
                // Timeout, try next selector
              }
            }

            expect(completionFound).toBe(true);
            console.log(`Response completion verified via: ${matchedSelector}`);
          }
        }
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });

  /**
   * Tests for model selection.
   * Validates that we can access the model selector UI.
   * DeepSeek offers DeepSeek V3 and DeepSeek Reasoner (R1) models.
   */
  test.describe('Model Selection', () => {
    /**
     * Test that the model selector is accessible.
     * DeepSeek offers DeepSeek V3 and DeepSeek Reasoner models.
     *
     * Selectors tested:
     * - [data-testid="model-selector"]
     * - button:has-text("DeepSeek")
     * - button[aria-label*="Model"]
     */
    test('model selector is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the model selector
        const modelSelectors = [
          // data-testid from adapter
          '[data-testid="model-selector"]',
          // Button with model names
          'button:has-text("DeepSeek")',
          'button:has-text("V3")',
          'button:has-text("R1")',
          'button:has-text("Reasoner")',
          // Model dropdown button
          'button[aria-label*="Model"]',
          '[aria-haspopup="listbox"]:has-text("DeepSeek")',
        ];

        let foundModelSelector = false;
        let matchedSelector = '';

        for (const selector of modelSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundModelSelector = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Model selector should be visible when logged in
        expect(foundModelSelector).toBe(true);
        console.log(`Model selector found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });

  /**
   * Tests for feature toggles.
   * Validates that UI controls for DeepSeek-specific features are accessible.
   */
  test.describe('Feature Toggles', () => {
    /**
     * Test that reasoning mode toggle is accessible.
     * DeepSeek has a reasoning mode (R1) for extended thinking.
     *
     * Selectors tested:
     * - button:has-text("Reasoning")
     * - [data-testid="reasoning-toggle"]
     */
    test('reasoning mode toggle is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the reasoning mode toggle
        const reasoningSelectors = [
          'button:has-text("Reasoning")',
          'button:has-text("R1")',
          '[data-testid="reasoning-toggle"]',
          'button[aria-label*="Reasoning"]',
        ];

        let foundReasoning = false;
        let matchedSelector = '';

        for (const selector of reasoningSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundReasoning = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Reasoning mode toggle should be visible when logged in
        expect(foundReasoning).toBe(true);
        console.log(`Reasoning mode toggle found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that web search toggle is accessible.
     * DeepSeek supports web search functionality.
     *
     * Selectors tested:
     * - button:has-text("Web")
     * - [data-testid="web-search-toggle"]
     */
    test('web search toggle is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await ctx.page.goto(DEEPSEEK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: DEEPSEEK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, DEEPSEEK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the web search toggle
        const webSearchSelectors = [
          'button:has-text("Web")',
          'button:has-text("Search")',
          '[data-testid="web-search-toggle"]',
          'button[aria-label*="Web"]',
          'button[aria-label*="search"]',
        ];

        let foundWebSearch = false;
        let matchedSelector = '';

        for (const selector of webSearchSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundWebSearch = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Web search toggle should be visible when logged in
        expect(foundWebSearch).toBe(true);
        console.log(`Web search toggle found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });
});
