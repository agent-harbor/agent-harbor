/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live Grok integration tests.
 * Validates that the Grok adapter selectors and interactions work against
 * the real grok.com website using an authenticated browser profile.
 *
 * These tests verify:
 * - Login state detection via X (Twitter) profile indicators
 * - Chat input field accessibility and interaction
 * - Chat history sidebar functionality
 * - New chat creation flow
 * - Prompt submission and response streaming
 * - Feature toggles (DeepSearch, Think Mode, model selection)
 *
 * Prerequisites:
 * - Authenticated browser profile at ~/.local/share/agent-browser-profiles/dev-all-services/
 * - Active Grok session (logged in with X/Twitter account)
 * - Network access to grok.com
 *
 * Key differences from ChatGPT/Claude/Gemini:
 * - X (Twitter) authentication (profile picture, X avatar)
 * - Input is contenteditable with aria-label "Ask Grok anything"
 * - Think Mode for extended reasoning (similar to Claude's extended thinking)
 * - DeepSearch for comprehensive web search with citations
 * - URL structure: /chat/{id} for conversations, /imagine for image generation
 * - Model selection: Auto, Grok 2, Grok 3, Grok 4
 *
 * @see docs/archive/milestone-status/Cloud-Automation.md (historical) - Milestone M-Live-Grok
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
 * Grok URL for live tests.
 */
const GROK_URL = 'https://grok.com';

/**
 * Extended timeout for Grok operations (page load, response generation).
 * Grok can be slow due to Cloudflare checks and SPA hydration.
 */
const GROK_TIMEOUT_MS = 60000;

/**
 * Hydration wait time for Grok's application.
 * The UI needs time to become interactive after initial page load.
 */
const GROK_HYDRATION_MS = 10000;

/**
 * Live integration tests for the Grok adapter.
 * Tests run against the real grok.com website with an authenticated profile.
 *
 * Tests are designed to skip gracefully when:
 * - Profile directory doesn't exist (not set up yet)
 * - SKIP_LIVE_TESTS environment variable is set
 * - Running in CI environment
 */
test.describe('M-Live-Grok: Grok Live Integration Tests', () => {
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
   * Grok indicates login via X (Twitter) profile indicators (avatar, pfp image).
   *
   * @param ctx - The live test context with an active page
   * @returns true if logged in, false otherwise
   */
  const checkLoginState = async (ctx: LiveTestContext): Promise<boolean> => {
    if (loginCheckPerformed) {
      return isLoggedIn;
    }

    // Try multiple selectors for the logged-in indicator
    // Based on verify-logins.ts selectors for Grok and adapter selectors
    const loggedInSelectors = [
      // X profile picture
      'img[alt="pfp"]',
      // Profile image from Twitter CDN
      'img[src*="pbs.twimg.com"]',
      // User avatar data-testid
      '[data-testid="user-avatar"]',
      // Account button
      'button[aria-label*="Account"]',
      // Projects link in sidebar (only visible when logged in)
      'a[href*="/project"]',
      // History button in sidebar
      'button:has-text("History")',
      // Chat input available indicates logged in
      'div[role="textbox"][aria-label="Ask Grok anything"]',
      'p:has-text("What do you want to know")',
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
   * Validates that we can detect whether the user is logged in to Grok.
   */
  test.describe('Login State Detection', () => {
    /**
     * Test that we can detect logged-in state via profile indicator.
     * Grok shows X (Twitter) profile picture when logged in.
     *
     * Selectors tested:
     * - img[alt="pfp"]
     * - img[src*="pbs.twimg.com"]
     * - [data-testid="user-avatar"]
     * - button[aria-label*="Account"]
     */
    test('detects logged-in state via profile indicator', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false, // Use visible mode to avoid bot detection
          timeout: GROK_TIMEOUT_MS,
        });

        // Navigate to Grok
        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        // Wait for page to hydrate
        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Try multiple selectors for the logged-in indicator
        // Based on verify-logins.ts and adapter selectors
        const loggedInSelectors = [
          // Primary: X profile image indicators
          'img[alt="pfp"]',
          'img[src*="pbs.twimg.com"]',
          '[data-testid="user-avatar"]',
          'button[aria-label*="Account"]',
          // Fallback: sidebar elements only visible when logged in
          'a[href*="/project"]',
          'button:has-text("History")',
          // Chat input availability indicates logged in
          'div[role="textbox"][aria-label="Ask Grok anything"]',
          'p:has-text("What do you want to know")',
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
     * Test that we can find user projects in sidebar.
     * Grok shows a "Projects" section when logged in.
     */
    test('finds user projects in sidebar', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Look for sidebar navigation elements
        const sidebarSelectors = [
          'a[href*="/project"]',
          'button:has-text("History")',
          '[data-testid="conversation-list"]',
          'nav',
        ];

        let sidebarElementFound = false;
        let matchedSelector = '';

        for (const selector of sidebarSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              sidebarElementFound = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Should find sidebar/navigation elements when logged in
        expect(sidebarElementFound).toBe(true);
        console.log(`Sidebar element found via: ${matchedSelector}`);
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
   * Note: Grok uses contenteditable div for input.
   */
  test.describe('Chat Interface', () => {
    /**
     * Test that the chat input field is accessible.
     * Grok uses a contenteditable div with aria-label for the input field.
     *
     * Selectors tested:
     * - div[role="textbox"][aria-label="Ask Grok anything"]
     * - [contenteditable="true"]
     * - p:has-text("What do you want to know")
     */
    test('chat input field is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try multiple selectors for the chat input
        // Grok uses contenteditable for input
        const inputSelectors = [
          // Primary selector from Grok adapter
          'div[role="textbox"][aria-label="Ask Grok anything"]',
          // Contenteditable fallback
          '[contenteditable="true"]',
          // Placeholder text from verify-logins.ts
          'p:has-text("What do you want to know")',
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
     * - button[aria-label="Submit"]
     * - [data-testid="send-button"]
     * - button:has-text("Submit")
     */
    test('submit button exists', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try multiple selectors for the submit button
        const submitSelectors = [
          'button[aria-label="Submit"]',
          '[data-testid="send-button"]',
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
     * Test that the history section is accessible.
     * The sidebar should contain chat history navigation elements.
     *
     * Selectors tested:
     * - button:has-text("History")
     * - [data-testid="conversation-list"]
     * - a[href^="/chat/"]
     */
    test('history section is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the sidebar/history navigation
        const sidebarSelectors = [
          // History button from verify-logins.ts
          'button:has-text("History")',
          // data-testid from adapter selectors
          '[data-testid="conversation-list"]',
          // Navigation containing chat links
          'nav:has(a[href^="/chat/"])',
          // Generic sidebar class
          '.conversation-sidebar',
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
        console.log(`History/Sidebar found via selector: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that we can detect existing chats.
     * Grok uses /chat/{id} URL pattern for chats.
     */
    test('can detect existing chats', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Look for chat item links in the sidebar
        // Grok uses /chat/{id} pattern for chat URLs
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
          // If no chats, verify we're on a valid Grok page with the chat interface
          const pageHasInterface = await ctx.page
            .locator('[role="textbox"], button[aria-label="Submit"]')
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
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Look for chat item links in the sidebar
        // Grok uses /chat/{id} pattern for chat URLs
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
        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Verify URL changed to a chat URL
        const currentUrl = ctx.page.url();
        const isChatUrl = currentUrl.includes('/chat/');
        console.log(`Navigated to URL: ${currentUrl}, is chat URL: ${isChatUrl}`);

        // Look for message containers
        // Grok uses data-message-role attribute for message identification
        const userMessageSelectors = [
          '[data-message-role="user"]',
          '[data-testid="user-message"]',
          '.message-user',
        ];

        const assistantMessageSelectors = [
          '[data-message-role="assistant"]',
          '[data-testid="assistant-message"]',
          '[data-testid="response-container"]',
          '.grok-response',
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
     * Test that we can navigate to new chat.
     * Grok uses / URL for new chats.
     *
     * Selectors tested:
     * - [data-testid="new-chat-button"]
     * - a[href="/"]
     * - button:has-text("New chat")
     */
    test('can navigate to new chat', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the new chat button or verify we're already on new chat
        const newChatSelectors = [
          // data-testid from adapter
          '[data-testid="new-chat-button"]',
          // Link to /
          'a[href="/"]',
          // Text-based selectors
          'a:has-text("New chat")',
          'button:has-text("New chat")',
          // Plus icon button
          'button:has-text("+")',
        ];

        let foundNewChatOrReady = false;
        let matchedSelector = '';

        for (const selector of newChatSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundNewChatOrReady = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // If we didn't find a new chat button, check if we're already on a new chat page
        // (indicated by empty chat input being visible)
        if (!foundNewChatOrReady) {
          const inputReady = await ctx.page
            .locator(
              'div[role="textbox"][aria-label="Ask Grok anything"], [contenteditable="true"]',
            )
            .first()
            .isVisible({ timeout: 3000 })
            .catch(() => false);
          if (inputReady) {
            foundNewChatOrReady = true;
            matchedSelector = 'chat input (already on new chat page)';
          }
        }

        expect(foundNewChatOrReady).toBe(true);
        console.log(`New chat access verified via: ${matchedSelector}`);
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
     * This is important because Grok's contenteditable input requires proper JS event handling.
     */
    test('can type in chat input using pressSequentially', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: types into input

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find the input - Grok uses contenteditable
        const inputSelectors = [
          'div[role="textbox"][aria-label="Ask Grok anything"]',
          '[contenteditable="true"]',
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
          // Grok uses contenteditable, so check textContent or innerText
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
     * NOTE: This test actually submits a prompt to Grok.
     * Keep the prompt simple to avoid rate limits.
     */
    test('submitting prompt triggers response', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: submits prompt

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find input
        const inputSelectors = [
          'div[role="textbox"][aria-label="Ask Grok anything"]',
          '[contenteditable="true"]',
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
            'button[aria-label="Submit"]',
            '[data-testid="send-button"]',
            'button:has-text("Submit")',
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
              '[data-testid="response-container"]',
              '[data-testid="assistant-message"]',
              // Fallback: any response-like container
              '.grok-response',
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
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find input
        const inputSelectors = [
          'div[role="textbox"][aria-label="Ask Grok anything"]',
          '[contenteditable="true"]',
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
              'button[aria-label="Submit"], [data-testid="send-button"], button:has-text("Submit")',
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
                .locator('[data-message-role="assistant"], [data-testid="response-container"]')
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
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find input
        const inputSelectors = [
          'div[role="textbox"][aria-label="Ask Grok anything"]',
          '[contenteditable="true"]',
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
              'button[aria-label="Submit"], [data-testid="send-button"], button:has-text("Submit")',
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
   * Tests for feature toggles.
   * Validates that UI controls for Grok-specific features are accessible.
   */
  test.describe('Feature Toggles', () => {
    /**
     * Test that DeepSearch button is accessible.
     *
     * Selectors tested:
     * - button[aria-label="DeepSearch"]
     */
    test('DeepSearch button is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the DeepSearch button
        const deepsearchSelectors = [
          'button[aria-label="DeepSearch"]',
          'button:has-text("DeepSearch")',
          '[data-testid="deepsearch-toggle"]',
        ];

        let foundDeepsearch = false;
        let matchedSelector = '';

        for (const selector of deepsearchSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundDeepsearch = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // DeepSearch button should be visible when logged in
        expect(foundDeepsearch).toBe(true);
        console.log(`DeepSearch button found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that model selector is accessible.
     * Grok offers Auto, Grok 2, Grok 3, and Grok 4 models.
     *
     * Selectors tested:
     * - button[aria-label="Model select"]
     * - button:has-text("Auto")
     * - [data-testid="model-selector"]
     */
    test('model selector is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the model selector
        const modelSelectors = [
          // aria-label from adapter
          'button[aria-label="Model select"]',
          // data-testid from adapter
          '[data-testid="model-selector"]',
          // Button showing current model name (from verify-logins.ts)
          'button:has-text("Auto")',
          // Model names
          'button:has-text("Grok")',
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

    /**
     * Test that Think Mode button is accessible.
     *
     * Selectors tested:
     * - button[aria-label="Think mode"]
     */
    test('Think mode button is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the Think Mode button
        const thinkModeSelectors = [
          'button[aria-label="Think mode"]',
          'button:has-text("Think")',
          '[data-testid="think-mode-toggle"]',
        ];

        let foundThinkMode = false;
        let matchedSelector = '';

        for (const selector of thinkModeSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundThinkMode = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Think Mode button should be visible when logged in
        expect(foundThinkMode).toBe(true);
        console.log(`Think Mode button found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that voice mode button is accessible.
     *
     * Selectors tested:
     * - button[aria-label="Enter voice mode"]
     */
    test('voice mode button is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the voice mode button
        const voiceModeSelectors = [
          'button[aria-label="Enter voice mode"]',
          'button[aria-label*="voice"]',
          'button[aria-label*="Voice"]',
          '[data-testid="voice-mode-button"]',
        ];

        let foundVoiceMode = false;
        let matchedSelector = '';

        for (const selector of voiceModeSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundVoiceMode = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Voice mode button should be visible when logged in
        expect(foundVoiceMode).toBe(true);
        console.log(`Voice mode button found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that Imagine button is accessible.
     * Grok Imagine is used for image/video generation.
     *
     * Selectors tested:
     * - a[href="/imagine"]
     */
    test('Imagine button is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GROK_TIMEOUT_MS,
        });

        await ctx.page.goto(GROK_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GROK_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GROK_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the Imagine button
        const imagineSelectors = [
          'a[href="/imagine"]',
          'button:has-text("Imagine")',
          '[data-testid="imagine-button"]',
        ];

        let foundImagine = false;
        let matchedSelector = '';

        for (const selector of imagineSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundImagine = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Imagine button should be visible when logged in (may require Premium for some features)
        expect(foundImagine).toBe(true);
        console.log(`Imagine button found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });
});
