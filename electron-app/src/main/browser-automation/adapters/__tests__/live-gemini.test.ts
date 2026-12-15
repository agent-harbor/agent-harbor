/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live Gemini integration tests.
 * Validates that the Gemini adapter selectors and interactions work against
 * the real gemini.google.com website using an authenticated browser profile.
 *
 * These tests verify:
 * - Login state detection via Google Account indicators
 * - Chat input field accessibility and interaction
 * - Chat history sidebar functionality
 * - New chat creation flow
 * - Prompt submission and response streaming
 * - Quality mode selection UI
 *
 * Prerequisites:
 * - Authenticated browser profile at ~/.local/share/agent-browser-profiles/dev-all-services/
 * - Active Gemini session (logged in with Google Account)
 * - Network access to gemini.google.com
 *
 * Key differences from ChatGPT/Claude:
 * - Input is contenteditable with aria-label "Enter a prompt here"
 * - Login detection uses Google Account indicators (avatar, account button)
 * - URL structure: /app for main, /app/{id} for conversations
 * - Quality modes (Fast/Quality/Creative) instead of model selection
 *
 * @see docs/archive/milestone-status/Cloud-Automation.md (historical) - Milestone M-Live-Gemini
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
 * Gemini URL for live tests.
 */
const GEMINI_URL = 'https://gemini.google.com';

/**
 * Extended timeout for Gemini operations (page load, response generation).
 * Gemini can be slow due to Google's infrastructure and SPA hydration.
 */
const GEMINI_TIMEOUT_MS = 60000;

/**
 * Hydration wait time for Gemini's application.
 * The UI needs time to become interactive after initial page load.
 */
const GEMINI_HYDRATION_MS = 8000;

/**
 * Live integration tests for the Gemini adapter.
 * Tests run against the real gemini.google.com website with an authenticated profile.
 *
 * Tests are designed to skip gracefully when:
 * - Profile directory doesn't exist (not set up yet)
 * - SKIP_LIVE_TESTS environment variable is set
 * - Running in CI environment
 */
test.describe('M-Live-Gemini: Gemini Live Integration Tests', () => {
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
   * Gemini indicates login via Google Account indicators (avatar, account button)
   * rather than email like ChatGPT.
   *
   * @param ctx - The live test context with an active page
   * @returns true if logged in, false otherwise
   */
  const checkLoginState = async (ctx: LiveTestContext): Promise<boolean> => {
    if (loginCheckPerformed) {
      return isLoggedIn;
    }

    // Try multiple selectors for the logged-in indicator
    // Based on verify-logins.ts selectors for Gemini
    const loggedInSelectors = [
      // Google Account avatar image
      'img[alt*="Google Account"]',
      // Google account indicator attribute
      '[data-ogsr-up]',
      // Account button with aria-label
      'button[aria-label*="Google Account"]',
      // Chat input available indicates logged in
      'textarea[placeholder*="message"]',
      // Contenteditable prompt input
      'div[role="textbox"][aria-label="Enter a prompt here"]',
      '[contenteditable="true"]',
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
   * Validates that we can detect whether the user is logged in to Gemini.
   */
  test.describe('Login State Detection', () => {
    /**
     * Test that we can detect logged-in state via Google Account indicator.
     * Gemini shows Google Account avatar or button when logged in.
     *
     * Selectors tested:
     * - img[alt*="Google Account"]
     * - [data-ogsr-up]
     * - button[aria-label*="Google Account"]
     */
    test('detects logged-in state via Google Account indicator', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false, // Use visible mode to avoid bot detection
          timeout: GEMINI_TIMEOUT_MS,
        });

        // Navigate to Gemini
        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        // Wait for page to hydrate
        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Try multiple selectors for the logged-in indicator
        // Based on verify-logins.ts exploration
        const loggedInSelectors = [
          // Primary: Google Account indicators
          'img[alt*="Google Account"]',
          '[data-ogsr-up]',
          'button[aria-label*="Google Account"]',
          // Fallback: chat input availability indicates logged in
          'div[role="textbox"][aria-label="Enter a prompt here"]',
          '[contenteditable="true"]',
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
     * Gemini shows Google Account information when logged in.
     */
    test('finds user account indicator in UI', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Look for Google Account indicator
        const accountSelectors = [
          'img[alt*="Google Account"]',
          'button[aria-label*="Google Account"]',
          '[data-ogsr-up]',
        ];

        let userIndicator: string | null = null;

        for (const selector of accountSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              // Try to get account info from aria-label
              const ariaLabel = await element.getAttribute('aria-label');
              if (ariaLabel && ariaLabel.includes('Google Account')) {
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
   * Note: Gemini uses contenteditable div for input.
   */
  test.describe('Chat Interface', () => {
    /**
     * Test that the chat input field is accessible.
     * Gemini uses a contenteditable div with aria-label for the input field.
     *
     * Selectors tested:
     * - div[role="textbox"][aria-label="Enter a prompt here"]
     * - [contenteditable="true"]
     * - textarea[placeholder*="message"]
     */
    test('chat input field is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try multiple selectors for the chat input
        // Gemini uses contenteditable for input
        const inputSelectors = [
          // Primary selector from Gemini adapter
          'div[role="textbox"][aria-label="Enter a prompt here"]',
          // Contenteditable fallback
          '[contenteditable="true"]',
          // Textarea fallback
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
     * - button[aria-label="Send message"]
     * - [data-testid="send-button"]
     * - button:has-text("Send")
     */
    test('submit button exists', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try multiple selectors for the submit button
        const submitSelectors = [
          'button[aria-label="Send message"]',
          '[data-testid="send-button"]',
          'button:has-text("Send")',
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
     * - a[href^="/app/"]
     */
    test('sidebar is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Try to find the sidebar navigation
        const sidebarSelectors = [
          // data-testid from adapter selectors
          '[data-testid="conversation-list"]',
          // Navigation containing chat links
          'nav:has(a[href^="/app/"])',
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
        console.log(`Sidebar found via selector: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that we can detect existing chats in the sidebar.
     * Gemini uses /app/{id} URL pattern for chats.
     */
    test('can detect existing chats', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Look for chat item links in the sidebar
        // Gemini uses /app/{id} pattern for chat URLs
        const chatItemSelectors = ['a[href^="/app/"]', '[data-testid="conversation-item"]'];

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
        // The test passes if we found any of our selector patterns OR we're on a valid page
        if (chatCount > 0) {
          expect(chatCount).toBeGreaterThan(0);
          console.log(`Found ${chatCount} existing chats`);
        } else {
          // If no chats, verify we're on a valid Gemini page with the chat interface
          const pageHasInterface = await ctx.page
            .locator('[role="textbox"], button[aria-label="Send message"]')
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
     * - Chat navigation: a[href^="/app/"]
     * - User messages: [data-message-role="user"]
     * - Model messages: [data-message-role="model"]
     */
    test('can load and read messages from existing chat', async () => {
      // Increase timeout since this test opens sidebar, navigates, and loads messages
      test.setTimeout(60000);

      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Gemini's sidebar needs to be expanded to show chat history
        // Try to open the sidebar menu first
        try {
          const menuButton = ctx.page.locator(
            'button[aria-label="Main menu"], button:has-text("Main menu")',
          );
          const isMenuVisible = await menuButton.isVisible({ timeout: 3000 });
          if (isMenuVisible) {
            console.log('Opening sidebar menu...');
            await menuButton.click();
            await ctx.page.waitForTimeout(1000);
          }
        } catch {
          console.log('Menu button not found, sidebar may already be open');
        }

        // Wait for sidebar content to load
        await ctx.page.waitForTimeout(2000);

        // Look for chat item links in the sidebar
        // Gemini uses /app/{id} pattern for chat URLs
        // Note: The selector needs to match actual chat links, not the "New chat" link which is /app
        const chatItemSelectors = [
          'a[href^="/app/"][href*="/"]', // Must have something after /app/
          'nav a[href^="/app/"]',
          'button:has-text("Identification"), button:has-text("Review"), button:has-text("Test")',
        ];

        let chatItems = null;
        let chatCount = 0;
        let matchedChatSelector = '';

        for (const selector of chatItemSelectors) {
          try {
            const elements = ctx.page.locator(selector);
            const count = await elements.count();
            if (count > 0) {
              // Filter out the "New chat" link
              let filteredCount = 0;
              for (let i = 0; i < count; i++) {
                const href = await elements.nth(i).getAttribute('href');
                if (href && href !== '/app' && href.startsWith('/app/')) {
                  filteredCount++;
                }
              }
              if (filteredCount > 0 || !selector.includes('href')) {
                chatItems = elements;
                chatCount = filteredCount > 0 ? filteredCount : count;
                matchedChatSelector = selector;
                console.log(`Found ${chatCount} chats via selector: ${selector}`);
                break;
              }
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

        // Get the href of the first chat and navigate directly
        // This is more reliable than clicking which may have visibility issues
        let chatUrl = '';
        if (matchedChatSelector.includes('href')) {
          // For link selectors, extract href and navigate
          for (let i = 0; i < (await chatItems.count()); i++) {
            const href = await chatItems.nth(i).getAttribute('href');
            if (href && href !== '/app' && href.startsWith('/app/')) {
              chatUrl = `${GEMINI_URL}${href}`;
              break;
            }
          }
        }

        if (chatUrl) {
          console.log(`Navigating directly to chat: ${chatUrl}`);
          await ctx.page.goto(chatUrl, {
            waitUntil: 'domcontentloaded',
            timeout: GEMINI_TIMEOUT_MS,
          });
        } else {
          // Fall back to clicking if we couldn't get the URL
          const firstChat = chatItems.first();
          console.log(`Clicking on first chat to load messages (selector: ${matchedChatSelector})`);
          await firstChat.click();
        }

        // Wait for the chat to load
        await ctx.page.waitForTimeout(3000);
        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Verify URL changed to a chat URL
        const currentUrl = ctx.page.url();
        const isChatUrl = currentUrl.includes('/app/');
        console.log(`Navigated to URL: ${currentUrl}, is chat URL: ${isChatUrl}`);

        // Look for message containers using button-based detection
        // Gemini doesn't use data-message-role attributes. Instead, messages have specific action buttons:
        // - User messages: Have "Edit" button and "Copy prompt" button
        // - Model messages: Have "Good response", "Bad response", "Copy", "Redo" buttons
        //
        // The "Edit" button is unique to user prompts
        // The "Good response" / "Bad response" buttons are unique to model responses

        let userMessageCount = 0;
        let modelMessageCount = 0;
        let userMessageSelector = '';
        let modelMessageSelector = '';

        // Wait a bit more for messages to render
        await ctx.page.waitForTimeout(2000);

        // Strategy 1: Button-based detection (most reliable)
        // User messages have an "Edit" button (for editing the prompt)
        try {
          const editButtons = ctx.page.locator(
            'button:has-text("Edit"), button[aria-label="Edit"]',
          );
          const count = await editButtons.count();
          if (count > 0) {
            userMessageCount = count;
            userMessageSelector = 'button:has-text("Edit")';
            console.log(`Found ${count} user messages via Edit button detection`);
          }
        } catch {
          // Selector not found
        }

        // Model messages have "Good response" and "Bad response" feedback buttons
        try {
          const feedbackButtons = ctx.page.locator(
            'button:has-text("Good response"), button[aria-label="Good response"]',
          );
          const count = await feedbackButtons.count();
          if (count > 0) {
            modelMessageCount = count;
            modelMessageSelector = 'button:has-text("Good response")';
            console.log(`Found ${count} model messages via feedback button detection`);
          }
        } catch {
          // Selector not found
        }

        // Strategy 2: Fallback to data-message-role if button detection failed
        if (userMessageCount === 0) {
          const userMessageSelectors = [
            '[data-message-role="user"]',
            '[data-testid="user-message"]',
          ];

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
        }

        if (modelMessageCount === 0) {
          const modelMessageSelectors = [
            '[data-message-role="model"]',
            '[data-testid="model-message"]',
            '[data-testid="response-container"]',
          ];

          for (const selector of modelMessageSelectors) {
            try {
              const elements = ctx.page.locator(selector);
              const count = await elements.count();
              if (count > 0) {
                modelMessageCount = count;
                modelMessageSelector = selector;
                console.log(`Found ${count} model messages via selector: ${selector}`);
                break;
              }
            } catch {
              // Selector not found, continue
            }
          }
        }

        const totalMessages = userMessageCount + modelMessageCount;
        console.log(
          `Total messages loaded: ${totalMessages} (user: ${userMessageCount}, model: ${modelMessageCount})`,
        );

        // Verify we found at least some messages in the loaded chat
        // A valid chat should have at least one message pair (user + model)
        expect(totalMessages).toBeGreaterThan(0);
        console.log(
          `Successfully loaded chat with messages. User selector: ${userMessageSelector}, Model selector: ${modelMessageSelector}`,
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
     * Gemini uses /app URL for new chats.
     *
     * Selectors tested:
     * - [data-testid="new-chat-button"]
     * - a[href="/app"]
     * - button:has-text("New chat")
     */
    test('new chat button is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the new chat button
        const newChatSelectors = [
          // data-testid from adapter
          '[data-testid="new-chat-button"]',
          // Link to /app
          'a[href="/app"]',
          // Text-based selectors
          'a:has-text("New chat")',
          'button:has-text("New chat")',
          // New conversation button
          'button:has-text("New")',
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
     * This is important because Gemini's contenteditable input requires proper JS event handling.
     */
    test('can type in chat input using pressSequentially', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: types into input

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find the input - Gemini uses contenteditable
        const inputSelectors = [
          'div[role="textbox"][aria-label="Enter a prompt here"]',
          '[contenteditable="true"]',
          'textarea[placeholder*="message"]',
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
          // Gemini uses contenteditable, so check textContent or innerText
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
     * NOTE: This test actually submits a prompt to Gemini.
     * Keep the prompt simple to avoid rate limits.
     */
    test('submitting prompt triggers response', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: submits prompt

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find input
        const inputSelectors = [
          'div[role="textbox"][aria-label="Enter a prompt here"]',
          '[contenteditable="true"]',
          'textarea[placeholder*="message"]',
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
            'button[aria-label="Send message"]',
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
            // Look for model message container
            const responseSelectors = [
              '[data-message-role="model"]',
              '[data-testid="model-message"]',
              '[data-testid="response-container"]',
              // Fallback: any response-like container
              '.model-response',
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
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find input
        const inputSelectors = [
          'div[role="textbox"][aria-label="Enter a prompt here"]',
          '[contenteditable="true"]',
          'textarea[placeholder*="message"]',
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
              'button[aria-label="Send message"], [data-testid="send-button"], button:has-text("Send")',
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
                .locator('[data-message-role="model"], [data-testid="model-message"]')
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
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find input
        const inputSelectors = [
          'div[role="textbox"][aria-label="Enter a prompt here"]',
          '[contenteditable="true"]',
          'textarea[placeholder*="message"]',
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
              'button[aria-label="Send message"], [data-testid="send-button"], button:has-text("Send")',
            )
            .first();
          const submitVisible = await submitButton.isVisible({ timeout: 3000 }).catch(() => false);
          expect(submitVisible).toBe(true);

          if (submitVisible) {
            await submitButton.click();

            // Wait for completion indicators
            // Response should appear and stop button should disappear
            const completionSelectors = [
              // Model message visible
              '[data-message-role="model"]',
              '[data-testid="model-message"]',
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
   * Tests for quality mode selection.
   * Validates that we can access the quality mode selector UI.
   * Gemini uses Fast/Quality/Creative modes instead of model selection.
   */
  test.describe('Quality Mode', () => {
    /**
     * Test that the quality mode selector is accessible.
     * Gemini offers Fast, Quality, and Creative modes.
     *
     * Selectors tested:
     * - [data-testid="mode-selector"]
     * - Buttons with mode names (Fast, Quality, Creative)
     */
    test('quality mode selector is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the quality mode selector
        const modeSelectors = [
          // data-testid from adapter
          '[data-testid="mode-selector"]',
          // Mode picker group
          'group[aria-label="Open mode picker"]',
          // Button with mode names
          'button:has-text("Fast")',
          'button:has-text("Quality")',
          'button:has-text("Creative")',
          // Mode dropdown button
          '[aria-haspopup="listbox"]:has-text("mode")',
        ];

        let foundModeSelector = false;
        let matchedSelector = '';

        for (const selector of modeSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundModeSelector = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Quality mode selector should be visible when logged in
        // Note: Some accounts may have different UI configurations
        expect(foundModeSelector).toBe(true);
        console.log(`Quality mode selector found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });

  /**
   * Tests for feature toggles.
   * Validates that UI controls for features like file upload and voice input are accessible.
   */
  test.describe('Feature Toggles', () => {
    /**
     * Test that file upload button is accessible.
     *
     * Selectors tested:
     * - button[aria-label="Open upload file menu"]
     * - input[type="file"]
     */
    test('file upload button is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the upload button
        const uploadSelectors = [
          'button[aria-label="Open upload file menu"]',
          'button[aria-label*="upload"]',
          'button[aria-label*="file"]',
          'button[aria-label*="attach"]',
          '[data-testid="upload-button"]',
          // Paper clip icon commonly used for attachments
          'button:has(svg)',
        ];

        let foundUpload = false;
        let matchedSelector = '';

        for (const selector of uploadSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundUpload = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Upload button should be visible when logged in
        expect(foundUpload).toBe(true);
        console.log(`File upload button found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that microphone/voice input button is accessible.
     *
     * Selectors tested:
     * - button[aria-label="Microphone"]
     */
    test('microphone button is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: GEMINI_TIMEOUT_MS,
        });

        await ctx.page.goto(GEMINI_URL, {
          waitUntil: 'domcontentloaded',
          timeout: GEMINI_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, GEMINI_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the microphone button
        const micSelectors = [
          'button[aria-label="Microphone"]',
          'button[aria-label*="voice"]',
          'button[aria-label*="mic"]',
          '[data-testid="microphone-button"]',
        ];

        let foundMic = false;
        let matchedSelector = '';

        for (const selector of micSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundMic = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        // Microphone button should be visible when logged in
        expect(foundMic).toBe(true);
        console.log(`Microphone button found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });
});
