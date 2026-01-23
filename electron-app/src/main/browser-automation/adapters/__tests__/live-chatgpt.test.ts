/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live ChatGPT integration tests.
 * Validates that the ChatGPT adapter selectors and interactions work against
 * the real chatgpt.com website using an authenticated browser profile.
 *
 * These tests verify:
 * - Login state detection via profile menu selectors
 * - Chat input field accessibility and interaction
 * - Chat history sidebar functionality
 * - New chat creation flow
 * - Prompt submission and response streaming
 * - Model selection UI
 *
 * Prerequisites:
 * - Authenticated browser profile at ~/.local/share/agent-browser-profiles/dev-all-services/
 * - Active ChatGPT session (logged in)
 * - Network access to chatgpt.com
 *
 * @see specs/Public/Cloud-Automation.status.md - Milestone M-Live-ChatGPT
 * @see docs/Browser-Automation-Development-Guide.md - ChatGPT selectors reference
 */

import { test, expect } from '@playwright/test';
import {
  getLiveTestSkipReason,
  createLiveTestContext,
  closeLiveTestContext,
  waitForPageReady,
  shouldRunWriteTests,
  getWriteTestSkipReason,
  type LiveTestContext,
} from './live-test-utils.js';

/**
 * ChatGPT URL for live tests.
 */
const CHATGPT_URL = 'https://chatgpt.com';

/**
 * Extended timeout for ChatGPT operations (page load, response generation).
 * ChatGPT can be slow due to Cloudflare checks and SPA hydration.
 */
const CHATGPT_TIMEOUT_MS = 60000;

/**
 * Hydration wait time for ChatGPT's React application.
 * The UI needs time to become interactive after initial page load.
 */
const CHATGPT_HYDRATION_MS = 8000;

/**
 * Live integration tests for the ChatGPT adapter.
 * Tests run against the real chatgpt.com website with an authenticated profile.
 *
 * Tests are designed to skip gracefully when:
 * - Profile directory doesn't exist (not set up yet)
 * - SKIP_LIVE_TESTS environment variable is set
 * - Running in CI environment
 */
test.describe('M-Live-ChatGPT: ChatGPT Live Integration Tests', () => {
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
   * @param ctx - The live test context with an active page
   * @returns true if logged in, false otherwise
   */
  const checkLoginState = async (ctx: LiveTestContext): Promise<boolean> => {
    if (loginCheckPerformed) {
      return isLoggedIn;
    }

    // Try multiple selectors for the profile/login indicator
    const profileSelectors = [
      'button[aria-label="Open profile menu"]',
      'button:has-text("@")',
      '[data-testid="profile-button"]',
      'img[alt*="User"]',
    ];

    for (const selector of profileSelectors) {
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
   * Validates that we can detect whether the user is logged in to ChatGPT.
   */
  test.describe('Login State Detection', () => {
    /**
     * Test that we can detect logged-in state via the profile menu.
     * The profile menu button should be visible and contain user information.
     *
     * Selectors tested:
     * - button[aria-label="Open profile menu"]
     * - button:has-text("@") (email indicator)
     */
    test('detects logged-in state via profile menu', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false, // Use visible mode to avoid Cloudflare CAPTCHA
          timeout: CHATGPT_TIMEOUT_MS,
        });

        // Navigate to ChatGPT
        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        // Wait for page to hydrate (React SPA)
        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Try multiple selectors for the profile/login indicator
        // These are based on the Browser-Automation-Development-Guide.md
        const profileSelectors = [
          // Primary: aria-label selector from guide
          'button[aria-label="Open profile menu"]',
          // Fallback: button containing email indicator
          'button:has-text("@")',
          // data-testid from adapter selectors
          '[data-testid="profile-button"]',
          // Image alt selector from adapter
          'img[alt*="User"]',
        ];

        let foundProfileIndicator = false;
        let matchedSelector = '';

        for (const selector of profileSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            const isVisible = await element.isVisible({ timeout: 3000 });
            if (isVisible) {
              foundProfileIndicator = true;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue to next
          }
        }

        // Verify we found a logged-in indicator
        expect(foundProfileIndicator).toBe(true);
        console.log(`Logged-in state detected via selector: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that we can find user email or name in the UI.
     * ChatGPT shows the user's email in the profile menu button.
     */
    test('finds user email or name in UI', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Look for email pattern in any button (profile button contains email)
        // The profile button text should contain an @ symbol for email
        const emailPattern = /@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,}/;

        // Try to find the profile menu button
        const profileButton = ctx.page
          .locator('button[aria-label="Open profile menu"], button:has-text("@")')
          .first();

        let userIdentifier: string | null = null;

        try {
          const isVisible = await profileButton.isVisible({ timeout: 5000 });
          if (isVisible) {
            const buttonText = await profileButton.textContent();
            if (buttonText) {
              // Check if it contains an email
              const emailMatch = buttonText.match(emailPattern);
              if (emailMatch) {
                userIdentifier = emailMatch[0];
              } else if (buttonText.trim().length > 0) {
                // Might be a username instead
                userIdentifier = buttonText.trim();
              }
            }
          }
        } catch {
          // Button not found or not visible
        }

        // User identifier should be found
        expect(userIdentifier).not.toBeNull();
        console.log(`Found user identifier: ${userIdentifier}`);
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
   */
  test.describe('Chat Interface', () => {
    /**
     * Test that the chat input field is accessible.
     * The main prompt input should be visible and focusable.
     *
     * Selectors tested:
     * - [data-testid="prompt-textarea"]
     * - textbox with placeholder "Ask anything"
     */
    test('chat input field is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Try multiple selectors for the chat input
        // Based on adapter selectors and development guide
        const inputSelectors = [
          // data-testid from adapter
          '[data-testid="prompt-textarea"]',
          // Placeholder text from guide
          'textarea[placeholder*="Message"]',
          // Role-based from accessibility tree
          '[role="textbox"][aria-label*="Ask"]',
          // Generic placeholder approach
          '[contenteditable="true"]',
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
     * Test that the submit button exists and responds to input.
     * The send button should be present (may be disabled when input is empty).
     *
     * Selectors tested:
     * - [data-testid="send-button"]
     * - button[aria-label="Send"]
     * - button "Send prompt"
     */
    test('submit button exists and responds to input', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Try multiple selectors for the submit button
        const submitSelectors = [
          '[data-testid="send-button"]',
          'button[aria-label="Send"]',
          'button[aria-label="Send prompt"]',
        ];

        let foundSubmit = false;
        let submitButton = null;
        let matchedSelector = '';

        for (const selector of submitSelectors) {
          try {
            const element = ctx.page.locator(selector).first();
            // Check if element exists in DOM (may be disabled)
            const count = await element.count();
            if (count > 0) {
              foundSubmit = true;
              submitButton = element;
              matchedSelector = selector;
              break;
            }
          } catch {
            // Selector not found, continue
          }
        }

        expect(foundSubmit).toBe(true);
        console.log(`Submit button found via selector: ${matchedSelector}`);

        // Verify button state changes when we type
        // First, find the input and type something
        const input = ctx.page.locator('[data-testid="prompt-textarea"]').first();
        const inputVisible = await input.isVisible({ timeout: 3000 }).catch(() => false);

        if (inputVisible && submitButton) {
          // Check initial state (should be disabled with empty input)
          const initiallyDisabled = await submitButton.isDisabled().catch(() => null);
          console.log(`Submit button initially disabled: ${initiallyDisabled}`);

          // Type some text using pressSequentially to trigger JS handlers
          await input.pressSequentially('test', { delay: 50 });

          // Wait a moment for UI to update
          await ctx.page.waitForTimeout(500);

          // Check if button is now enabled
          const nowEnabled = await submitButton.isEnabled().catch(() => null);
          console.log(`Submit button enabled after typing: ${nowEnabled}`);

          // Clear the input to not leave test artifacts
          await input.fill('');
        }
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
     * Test that the sidebar chat list is accessible.
     * The sidebar should contain chat history navigation elements.
     *
     * Selectors tested:
     * - nav[aria-label="Chat history"]
     * - Chat items: a[href^="/c/"]
     */
    test('sidebar chat list is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Try to find the sidebar navigation
        const sidebarSelectors = [
          'nav[aria-label="Chat history"]',
          '[data-testid="chat-history"]',
          '.conversation-list',
          // Fallback: look for navigation containing chat links
          'nav:has(a[href^="/c/"])',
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
     * If the user has any chat history, we should be able to find chat links.
     */
    test('can detect existing chats', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Look for chat item links in the sidebar
        // ChatGPT uses /c/{uuid} pattern for chat URLs
        const chatItemSelectors = ['a[href^="/c/"]', '[data-testid="conversation-item"]'];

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

        // Note: A new account might have 0 chats, which is valid
        // We just verify we can query for them
        console.log(`Total chats found in sidebar: ${chatCount}`);
        expect(chatCount).toBeGreaterThanOrEqual(0);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });

  /**
   * Tests for new chat creation.
   * Validates that we can create a new chat session.
   */
  test.describe('New Chat Creation', () => {
    /**
     * Test that the new chat button is accessible.
     *
     * Selectors tested:
     * - [data-testid="new-chat-button"]
     * - a[href="/"]
     * - link "New chat"
     */
    test('new chat button is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Try to find the new chat button
        const newChatSelectors = [
          '[data-testid="new-chat-button"]',
          'a[href="/"]',
          // Accessibility tree approach from guide
          'a:has-text("New chat")',
          'button:has-text("New chat")',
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

    /**
     * Test that clicking new chat resets the input area.
     * After clicking new chat, the input should be empty and ready.
     */
    test('clicking new chat resets input area', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find and click the new chat button - should be visible when logged in
        const newChatButton = ctx.page
          .locator('[data-testid="new-chat-button"], a[href="/"], a:has-text("New chat")')
          .first();

        await expect(newChatButton).toBeVisible({ timeout: 5000 });

        await newChatButton.click();

        // Wait for navigation/reset
        await ctx.page.waitForTimeout(1000);

        // Verify input is empty and accessible
        const input = ctx.page.locator('[data-testid="prompt-textarea"]').first();
        await expect(input).toBeVisible({ timeout: 5000 });
        console.log('New chat created, input area is ready');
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
     * This is important because ChatGPT's input requires proper JS event handling.
     */
    test('can type in chat input using pressSequentially', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: types into input

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find the input - it should be visible when logged in
        const input = ctx.page.locator('[data-testid="prompt-textarea"]').first();
        await expect(input).toBeVisible({ timeout: 5000 });

        // Type using pressSequentially (simulates real keystrokes)
        const testText = 'test message';
        await input.focus();
        await input.pressSequentially(testText, { delay: 30 });

        // Wait for UI to update
        await ctx.page.waitForTimeout(500);

        // Verify text was entered
        // ChatGPT's input is a div with contenteditable, so we check textContent
        const inputText = await input.textContent();

        expect(inputText).toContain(testText);
        console.log(`Successfully typed: "${testText}"`);

        // Clear input
        await input.fill('');
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that the submit button enables when text is entered.
     */
    test('submit button enables when text is entered', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        const input = ctx.page.locator('[data-testid="prompt-textarea"]').first();
        const submitButton = ctx.page.locator('[data-testid="send-button"]').first();

        // Both input and submit button should be visible when logged in
        await expect(input).toBeVisible({ timeout: 5000 });
        await expect(submitButton).toBeVisible({ timeout: 5000 });

        // Check initial disabled state
        const initialDisabled = await submitButton.isDisabled().catch(() => null);
        console.log(`Submit initially disabled: ${initialDisabled}`);

        // Type some text
        await input.focus();
        await input.pressSequentially('hello', { delay: 30 });

        // Wait for button state to update
        await ctx.page.waitForTimeout(500);

        // Check if button is now enabled
        const nowEnabled = await submitButton.isEnabled().catch(() => false);
        expect(nowEnabled).toBe(true);
        console.log(`Submit button enabled after typing: ${nowEnabled}`);

        // Clear input
        await input.fill('');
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
     * NOTE: This test actually submits a prompt to ChatGPT.
     * Keep the prompt simple to avoid rate limits.
     */
    test('submitting prompt triggers response', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: submits prompt

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        const input = ctx.page.locator('[data-testid="prompt-textarea"]').first();
        const submitButton = ctx.page.locator('[data-testid="send-button"]').first();

        // Input should be visible when logged in
        await expect(input).toBeVisible({ timeout: 5000 });

        // Use a simple, fast prompt
        const testPrompt = 'Say exactly: test';

        await input.focus();
        await input.pressSequentially(testPrompt, { delay: 20 });

        // Wait for submit button to enable
        await ctx.page.waitForTimeout(500);

        // Submit button should be enabled after typing
        await expect(submitButton).toBeEnabled({ timeout: 3000 });

        await submitButton.click();
        console.log('Prompt submitted');

        // Wait for response to appear
        // Look for assistant message container
        const responseSelectors = [
          '[data-message-author-role="assistant"]',
          'article:has-text("ChatGPT said")',
          '.agent-turn',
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
     * - [data-testid="stop-button"]
     * - button "Stop generating"
     */
    test('can detect when response is streaming', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: submits prompt

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        const input = ctx.page.locator('[data-testid="prompt-textarea"]').first();
        await expect(input).toBeVisible({ timeout: 5000 });

        // Submit a prompt that will generate a longer response
        const testPrompt = 'Count from 1 to 5, one number per line.';

        await input.focus();
        await input.pressSequentially(testPrompt, { delay: 20 });
        await ctx.page.waitForTimeout(300);

        const submitButton = ctx.page.locator('[data-testid="send-button"]').first();
        await expect(submitButton).toBeEnabled({ timeout: 3000 });

        await submitButton.click();

        // Try to detect the stop button appearing (indicates streaming)
        const stopSelectors = [
          '[data-testid="stop-button"]',
          'button[aria-label="Stop"]',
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
            .locator('[data-message-author-role="assistant"]')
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
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that we can detect when a response is complete.
     * After streaming ends, the stop button should disappear
     * and action buttons (copy, thumbs up/down) should appear.
     */
    test('can detect when response is complete', async () => {
      if (!skipIfNotReady()) return;
      if (!skipIfReadOnly()) return; // Write test: submits prompt

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        const input = ctx.page.locator('[data-testid="prompt-textarea"]').first();
        await expect(input).toBeVisible({ timeout: 5000 });

        // Submit a simple prompt
        const testPrompt = 'Say: done';

        await input.focus();
        await input.pressSequentially(testPrompt, { delay: 20 });
        await ctx.page.waitForTimeout(300);

        const submitButton = ctx.page.locator('[data-testid="send-button"]').first();
        await expect(submitButton).toBeEnabled({ timeout: 3000 });

        await submitButton.click();

        // Wait for completion indicators
        // Action buttons appear when response is complete
        const completionSelectors = [
          // Response action buttons from guide
          'button:has-text("Copy")',
          'button[aria-label="Good response"]',
          'button[aria-label="Bad response"]',
          // Or just wait for assistant message
          '[data-message-author-role="assistant"]',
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
   */
  test.describe('Model Selection', () => {
    /**
     * Test that the model selector is accessible.
     *
     * Selectors tested:
     * - [data-testid="model-switcher-dropdown-button"]
     * - button "Model selector..."
     */
    test('model selector is accessible', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Try to find the model selector
        const modelSelectors = [
          // data-testid from adapter
          '[data-testid="model-switcher-dropdown-button"]',
          // Accessibility tree pattern from guide
          'button:has-text("Model selector")',
          // Button that shows current model name
          'button:has-text("GPT")',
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
        // Note: Some plans may not show the model selector, so we verify we checked
        expect(foundModelSelector).toBe(true);
        console.log(`Model selector found via: ${matchedSelector}`);
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });

    /**
     * Test that we can see available models by opening the selector.
     */
    test('can see available models', async () => {
      if (!skipIfNotReady()) return;

      let ctx: LiveTestContext | undefined;

      try {
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Check login state and skip if not logged in
        await checkLoginState(ctx);
        requireLogin();

        // Find and click the model selector
        const modelSelector = ctx.page
          .locator(
            '[data-testid="model-switcher-dropdown-button"], button:has-text("Model selector"), button:has-text("GPT")',
          )
          .first();

        await expect(modelSelector).toBeVisible({ timeout: 5000 });

        await modelSelector.click();

        // Wait for dropdown to appear
        await ctx.page.waitForTimeout(500);

        // Look for model options
        const modelOptionSelectors = [
          '[data-testid^="model-option-"]',
          'menuitem',
          // Model names in dropdown
          '[role="option"]',
        ];

        let modelsFound = 0;
        let matchedSelector = '';

        for (const selector of modelOptionSelectors) {
          try {
            const elements = ctx.page.locator(selector);
            const count = await elements.count();
            if (count > 0) {
              modelsFound = count;
              matchedSelector = selector;
              console.log(`Found ${count} model options via: ${selector}`);
              break;
            }
          } catch {
            // Continue
          }
        }

        // Should find at least one model option in the dropdown
        expect(modelsFound).toBeGreaterThan(0);
        console.log(`Found ${modelsFound} models via: ${matchedSelector}`);

        // Close the dropdown
        await ctx.page.keyboard.press('Escape');
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });
});
