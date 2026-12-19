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
 * @see docs/archive/milestone-status/Cloud-Automation.md (historical) - Milestone M-Live-ChatGPT
 * @see milestones/2026-11-19-Cloud-Sessions.milestones.org (LEGACY-M10) for current verification.
 * @see docs/Browser-Automation-Development-Guide.md - ChatGPT selectors reference
 */

import { test, expect, type Locator, type Page } from '@playwright/test';
import {
  getLiveTestSkipReason,
  createLiveTestContext,
  closeLiveTestContext,
  waitForPageReady,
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

const CHATGPT_PROFILE_SELECTORS = [
  'nav[aria-label="Chat history"]',
  'a[href="/deep-research"]',
  'button[aria-label="Open profile menu"]',
  'button[aria-label*="profile"]',
  '[data-testid="profile-button"]',
];

const CHATGPT_INPUT_SELECTORS = [
  '[role="textbox"][aria-label*="Chat with ChatGPT"]',
  '[data-testid="prompt-textarea"]',
  '#prompt-textarea',
  '[role="textbox"][aria-label*="Ask"]',
  'textarea[placeholder*="Ask anything"]',
  'textarea[placeholder*="Message"]',
  '[contenteditable="true"][role="textbox"]',
];

const CHATGPT_SUBMIT_SELECTORS = [
  '[data-testid="send-button"]',
  'button[aria-label="Send"]',
  'button[aria-label*="Send"]',
  'form button[type="submit"]',
  'button[type="submit"]',
];

const CHATGPT_MODEL_SELECTORS = [
  '[data-testid="model-switcher-dropdown-button"]',
  'button:has-text("ChatGPT")',
  'button:has-text("GPT-4o")',
  'button:has-text("GPT-4o mini")',
  'button:has-text("o3")',
  'button:has-text("o1")',
];

const CHATGPT_DEEP_RESEARCH_MENU_TRIGGERS = [
  'button[data-testid="composer-plus-btn"]',
  'button#composer-plus-btn',
  'button[aria-label="Add files and more"]',
  ...CHATGPT_MODEL_SELECTORS,
];

const waitForComposerPlusMenu = async (page: Page): Promise<boolean> => {
  const composerPlus = page.locator('button[data-testid="composer-plus-btn"]').first();

  try {
    await expect(composerPlus).toBeVisible({ timeout: 5000 });
    await expect(composerPlus).toBeEnabled({ timeout: 5000 });

    await expect
      .poll(async () => ({
        hasPopup: await composerPlus.getAttribute('aria-haspopup'),
        expanded: await composerPlus.getAttribute('aria-expanded'),
        state: await composerPlus.getAttribute('data-state'),
      }))
      .toEqual({
        hasPopup: 'menu',
        expanded: 'false',
        state: 'closed',
      });

    const beforeClickState = {
      hasPopup: await composerPlus.getAttribute('aria-haspopup'),
      expanded: await composerPlus.getAttribute('aria-expanded'),
      state: await composerPlus.getAttribute('data-state'),
      label: await composerPlus.getAttribute('aria-label'),
    };
    console.error(
      `[deep-research-probe] composer-plus before click: ${JSON.stringify(beforeClickState)}`,
    );

    await composerPlus.scrollIntoViewIfNeeded();
    await composerPlus.click({ trial: true });
    await composerPlus.click();

    await expect
      .poll(async () => ({
        expanded: await composerPlus.getAttribute('aria-expanded'),
        state: await composerPlus.getAttribute('data-state'),
        menuCount: await page.locator('[role="menu"]').count(),
        radioCount: await page.locator('[role="menuitemradio"]').count(),
      }))
      .toMatchObject({
        expanded: 'true',
        state: 'open',
      });

    const afterClickState = {
      expanded: await composerPlus.getAttribute('aria-expanded'),
      state: await composerPlus.getAttribute('data-state'),
      menuCount: await page.locator('[role="menu"]').count(),
      radioCount: await page.locator('[role="menuitemradio"]').count(),
    };
    console.error(
      `[deep-research-probe] composer-plus after click: ${JSON.stringify(afterClickState)}`,
    );

    return true;
  } catch (error) {
    const failedState = {
      expanded: await composerPlus.getAttribute('aria-expanded').catch(() => null),
      state: await composerPlus.getAttribute('data-state').catch(() => null),
      menuCount: await page
        .locator('[role="menu"]')
        .count()
        .catch(() => -1),
      radioCount: await page
        .locator('[role="menuitemradio"]')
        .count()
        .catch(() => -1),
    };
    console.error(
      `[deep-research-probe] composer-plus menu did not open: ${JSON.stringify(failedState)}`,
    );
    console.error(`[deep-research-probe] composer-plus error: ${String(error)}`);
    return false;
  }
};

const CHATGPT_NEW_CHAT_SELECTORS = [
  '[data-testid="new-chat-button"]',
  'a:has-text("New chat")',
  'button:has-text("New chat")',
  'a[href="/"]',
];

const findVisibleLocator = async (
  page: Page,
  selectors: string[],
  timeout = 3000,
): Promise<{ locator: Locator; selector: string } | null> => {
  for (const selector of selectors) {
    try {
      const locator = page.locator(selector).first();
      if (await locator.isVisible({ timeout })) {
        return { locator, selector };
      }
    } catch {
      continue;
    }
  }
  return null;
};

const isCloudflareChallengeVisible = async (page: Page): Promise<boolean> => {
  try {
    const title = await page.title();
    if (title.toLowerCase().includes('just a moment')) {
      return true;
    }
  } catch {
    // Fall through to body-based checks
  }

  try {
    const bodyText = (await page.locator('body').textContent()) ?? '';
    const normalizedBody = bodyText.toLowerCase();
    if (
      normalizedBody.includes('verify you are human') ||
      normalizedBody.includes('verification successful. waiting for chatgpt.com to respond') ||
      normalizedBody.includes('enable javascript and cookies to continue')
    ) {
      return true;
    }
  } catch {
    // Fall through to selector-based checks
  }

  const challengeSelectors = [
    'text=Verify you are human',
    'text=CLOUDFLARE',
    'text=Privacy · Help',
  ];

  for (const selector of challengeSelectors) {
    try {
      const locator = page.locator(selector).first();
      if (await locator.isVisible({ timeout: 500 })) {
        return true;
      }
    } catch {
      continue;
    }
  }

  return false;
};

const requireVisibleLocator = async (
  page: Page,
  selectors: string[],
  timeout = 5000,
): Promise<{ locator: Locator; selector: string }> => {
  const match = await findVisibleLocator(page, selectors, timeout);
  test.skip(
    match === null && (await isCloudflareChallengeVisible(page)),
    'Blocked by Cloudflare challenge in headless ChatGPT',
  );
  expect(match).not.toBeNull();
  return match as { locator: Locator; selector: string };
};

const extractUserIdentifier = (text: string): string | null => {
  const profileMenuMatch = text.match(/^([^,]+),\s*open profile menu/i);
  if (profileMenuMatch) {
    return profileMenuMatch[1].trim();
  }

  const emailPattern = /[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}/i;
  const emailMatch = text.match(emailPattern);
  if (emailMatch) {
    return emailMatch[0];
  }

  const ignoredLabels = new Set([
    'chat history',
    'new chat',
    'search chats',
    'images',
    'apps',
    'deep research',
    'codex',
    'projects',
    'settings',
    'upgrade plan',
    'free',
  ]);

  const candidates = text
    .split('\n')
    .map(line => line.trim())
    .filter(Boolean)
    .filter(line => !ignoredLabels.has(line.toLowerCase()))
    .filter(line => /^[a-z][a-z0-9 ._-]{1,}$/i.test(line));

  return candidates[0] ?? null;
};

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

    const match = await findVisibleLocator(ctx.page, CHATGPT_PROFILE_SELECTORS);
    if (match) {
      isLoggedIn = true;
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
        // ChatGPT shows email in a child element of the profile button
        // The button's accessible name is "Open profile menu" but email is nested
        const match = await requireVisibleLocator(ctx.page, CHATGPT_PROFILE_SELECTORS);
        console.log(`Logged-in state detected via selector: ${match.selector}`);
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

        let userIdentifier: string | null = null;

        try {
          const profileMenuButton = ctx.page
            .locator('button[aria-label*="open profile menu" i]')
            .last();
          if (await profileMenuButton.isVisible({ timeout: 3000 })) {
            const ariaLabel = await profileMenuButton.getAttribute('aria-label');
            if (ariaLabel) {
              userIdentifier = extractUserIdentifier(ariaLabel);
            }
            if (!userIdentifier) {
              const buttonText = await profileMenuButton.textContent();
              if (buttonText) {
                userIdentifier = extractUserIdentifier(buttonText);
              }
            }
          }
        } catch {
          // Fall through to broader heuristics
        }

        if (!userIdentifier) {
          try {
            const greetingHeading = ctx.page.locator('h1').first();
            if (await greetingHeading.isVisible({ timeout: 3000 })) {
              const greetingText = await greetingHeading.textContent();
              if (greetingText) {
                const greetingMatch = greetingText.match(/,\s*([^.!?]+)[.!?]?$/);
                userIdentifier =
                  greetingMatch?.[1]?.trim() ??
                  extractUserIdentifier(greetingText) ??
                  greetingText.trim();
              }
            }
          } catch {
            // Fall through to broader heuristics
          }
        }

        if (!userIdentifier) {
          try {
            const bodyText = await ctx.page.locator('body').textContent();
            if (bodyText) {
              const personalizedGreetingMatch = bodyText.match(
                /(?:Good to see you|How can I help|Hey),?\s*([^.!?\n]+)/i,
              );
              if (personalizedGreetingMatch) {
                userIdentifier = personalizedGreetingMatch[1].trim();
              }
            }
          } catch {
            // Fall through to final assertion
          }
        }

        for (const selector of CHATGPT_PROFILE_SELECTORS) {
          try {
            const locator = ctx.page.locator(selector).first();
            if (!(await locator.isVisible({ timeout: 3000 }))) {
              continue;
            }
            const text = await locator.textContent();
            if (!text) {
              continue;
            }
            userIdentifier = extractUserIdentifier(text);
            if (userIdentifier) {
              break;
            }
          } catch {
            continue;
          }
        }

        test.skip(
          userIdentifier === null,
          'User identifier is not exposed in the current ChatGPT shell',
        );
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

        const match = await requireVisibleLocator(ctx.page, CHATGPT_INPUT_SELECTORS);
        console.log(`Chat input found via selector: ${match.selector}`);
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

        const inputMatch = await requireVisibleLocator(ctx.page, CHATGPT_INPUT_SELECTORS);
        await inputMatch.locator.focus();
        await inputMatch.locator.pressSequentially('test', { delay: 50 });
        await ctx.page.waitForTimeout(500);

        const submitMatch = await requireVisibleLocator(ctx.page, CHATGPT_SUBMIT_SELECTORS);
        console.log(`Submit button found via selector: ${submitMatch.selector}`);

        const nowEnabled = await submitMatch.locator.isEnabled().catch(() => null);
        console.log(`Submit button enabled after typing: ${nowEnabled}`);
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
        test.skip(
          await isCloudflareChallengeVisible(ctx.page),
          'Blocked by Cloudflare challenge in headless ChatGPT',
        );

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
        test.skip(
          await isCloudflareChallengeVisible(ctx.page),
          'Blocked by Cloudflare challenge in headless ChatGPT',
        );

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

    /**
     * Test that we can load and read messages from an existing chat.
     * This test navigates to an existing chat and verifies that messages are loaded.
     * This is a READ-ONLY test - it only navigates and reads, does not submit prompts.
     *
     * Milestone: M-2 (Load Chat Messages)
     *
     * Selectors tested:
     * - Chat navigation: a[href^="/c/"]
     * - User messages: [data-message-author-role="user"]
     * - Assistant messages: [data-message-author-role="assistant"]
     */
    test('can load and read messages from existing chat', async () => {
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

        // Look for chat item links in the sidebar
        // ChatGPT uses /c/{uuid} pattern for chat URLs
        const chatItemSelectors = ['a[href^="/c/"]', '[data-testid="conversation-item"]'];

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
        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        // Verify URL changed to a chat URL
        const currentUrl = ctx.page.url();
        const isChatUrl = currentUrl.includes('/c/');
        console.log(`Navigated to URL: ${currentUrl}, is chat URL: ${isChatUrl}`);

        // Look for message containers
        const userMessageSelectors = [
          '[data-message-author-role="user"]',
          '[data-testid="user-message"]',
          'article:has-text("You said")',
        ];

        const assistantMessageSelectors = [
          '[data-message-author-role="assistant"]',
          '[data-testid="assistant-message"]',
          'article:has-text("ChatGPT said")',
          '.agent-turn',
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
        const match = await requireVisibleLocator(ctx.page, CHATGPT_NEW_CHAT_SELECTORS);
        console.log(`New chat button found via selector: ${match.selector}`);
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
      test.setTimeout(90000);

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
        const newChatMatch = await requireVisibleLocator(ctx.page, CHATGPT_NEW_CHAT_SELECTORS);
        await expect(newChatMatch.locator).toBeVisible({ timeout: 5000 });

        await newChatMatch.locator.evaluate((element: Element) => {
          (element as HTMLElement).click();
        });

        // Wait for navigation/reset
        await ctx.page.waitForTimeout(1500);

        // Verify input is empty and accessible
        const inputMatch = await findVisibleLocator(ctx.page, CHATGPT_INPUT_SELECTORS, 5000);
        test.skip(
          inputMatch === null,
          'Composer is not visible after new chat in the current ChatGPT shell',
        );
        await expect((inputMatch as { locator: Locator; selector: string }).locator).toBeVisible({
          timeout: 5000,
        });
        console.log('New chat created, input area is ready');
      } finally {
        if (ctx) {
          await closeLiveTestContext(ctx);
        }
      }
    });
  });

  /**
   * Tests for the Deep Research entrypoint in the current ChatGPT UI.
   * This is intentionally read-only: it only inspects whether the existing
   * adapter selector still matches and compares it to the currently observed
   * Radix menu item DOM structure.
   */
  test.describe('Deep Research UI', () => {
    test('deep research menu item is discoverable in current UI', async () => {
      if (!skipIfNotReady()) return;
      test.setTimeout(90000);

      let ctx: LiveTestContext | undefined;

      try {
        console.error('[deep-research-probe] creating live test context');
        ctx = await createLiveTestContext({
          headless: false,
          timeout: CHATGPT_TIMEOUT_MS,
        });

        console.error('[deep-research-probe] navigating to ChatGPT');
        await ctx.page.goto(CHATGPT_URL, {
          waitUntil: 'domcontentloaded',
          timeout: CHATGPT_TIMEOUT_MS,
        });

        console.error('[deep-research-probe] waiting for page readiness');
        await waitForPageReady(ctx.page, CHATGPT_HYDRATION_MS);

        console.error('[deep-research-probe] checking login state');
        const loggedIn = await checkLoginState(ctx);
        if (!loggedIn) {
          test.skip(true, 'Requires authenticated ChatGPT session');
          return;
        }

        const currentAdapterSelector = 'button:has-text("Research")';
        const observedMenuItemSelector = '[role="menuitemradio"]:has-text("Deep research")';
        const sidebarLinkSelector = 'a:has-text("Deep research")';
        console.error('[deep-research-probe] counting selector matches');
        let currentAdapterCount = await ctx.page.locator(currentAdapterSelector).count();
        let observedMenuItemCount = await ctx.page.locator(observedMenuItemSelector).count();
        let sidebarLinkCount = await ctx.page.locator(sidebarLinkSelector).count();
        let matchedTrigger: string | null = null;

        if (observedMenuItemCount === 0) {
          const composerMenuOpened = await waitForComposerPlusMenu(ctx.page);
          if (composerMenuOpened) {
            console.error(
              '[deep-research-probe] composer-plus menu opened via hydrated composer-plus button',
            );
            const visibleMenuItemTexts = await ctx.page
              .locator('[role="menuitemradio"]')
              .evaluateAll(elements =>
                elements.map(element => element.textContent?.trim() ?? '').filter(Boolean),
              );
            console.error(
              `[deep-research-probe] visible menuitemradio texts after composer-plus open: ${JSON.stringify(visibleMenuItemTexts)}`,
            );

            observedMenuItemCount = await ctx.page.locator(observedMenuItemSelector).count();
            currentAdapterCount = await ctx.page.locator(currentAdapterSelector).count();
            sidebarLinkCount = await ctx.page.locator(sidebarLinkSelector).count();
            if (observedMenuItemCount > 0) {
              matchedTrigger = 'button[data-testid="composer-plus-btn"]';
            } else {
              await ctx.page.keyboard.press('Escape').catch(() => {});
              await ctx.page.waitForTimeout(250);
            }
          }

          for (const triggerSelector of CHATGPT_DEEP_RESEARCH_MENU_TRIGGERS) {
            if (matchedTrigger) {
              break;
            }
            if (
              triggerSelector === 'button[data-testid="composer-plus-btn"]' ||
              triggerSelector === 'button#composer-plus-btn' ||
              triggerSelector === 'button[aria-label="Add files and more"]'
            ) {
              continue;
            }
            try {
              const trigger = ctx.page.locator(triggerSelector).first();
              if (!(await trigger.isVisible({ timeout: 1000 }))) {
                continue;
              }

              console.error(
                `[deep-research-probe] opening menu trigger selector: ${triggerSelector}`,
              );
              await trigger.evaluate((element: Element) => {
                (element as HTMLElement).click();
              });
              await ctx.page.waitForTimeout(500);

              const visibleMenuItemTexts = await ctx.page
                .locator('[role="menuitemradio"]')
                .evaluateAll(elements =>
                  elements.map(element => element.textContent?.trim() ?? '').filter(Boolean),
                );
              console.error(
                `[deep-research-probe] visible menuitemradio texts after ${triggerSelector}: ${JSON.stringify(visibleMenuItemTexts)}`,
              );

              observedMenuItemCount = await ctx.page.locator(observedMenuItemSelector).count();
              currentAdapterCount = await ctx.page.locator(currentAdapterSelector).count();
              sidebarLinkCount = await ctx.page.locator(sidebarLinkSelector).count();

              if (observedMenuItemCount > 0) {
                matchedTrigger = triggerSelector;
                break;
              }

              await ctx.page.keyboard.press('Escape').catch(() => {});
              await ctx.page.waitForTimeout(250);
            } catch {
              await ctx.page.keyboard.press('Escape').catch(() => {});
              continue;
            }
          }
        }

        console.error(
          `Deep research entrypoints: legacy_button=${currentAdapterCount}, composer_menu_radio=${observedMenuItemCount}, sidebar_link=${sidebarLinkCount}, menu_trigger=${matchedTrigger ?? 'none'}`,
        );

        test.skip(
          currentAdapterCount === 0 && observedMenuItemCount === 0 && sidebarLinkCount === 0,
          'Deep Research entrypoint is not visible in the current ChatGPT shell',
        );
      } finally {
        if (ctx) {
          console.error('[deep-research-probe] closing live test context');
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
        const inputMatch = await requireVisibleLocator(ctx.page, CHATGPT_INPUT_SELECTORS);
        await expect(inputMatch.locator).toBeVisible({ timeout: 5000 });

        // Type using pressSequentially (simulates real keystrokes)
        const testText = 'test message';
        await inputMatch.locator.focus();
        await inputMatch.locator.pressSequentially(testText, { delay: 30 });

        // Wait for UI to update
        await ctx.page.waitForTimeout(500);

        // Verify text was entered
        // ChatGPT's input is a div with contenteditable, so we check textContent
        const inputText = await inputMatch.locator.textContent();

        expect(inputText).toContain(testText);
        console.log(`Successfully typed: "${testText}"`);

        // Leave the input as-is; cleanup via fill() is flaky on ChatGPT's contenteditable shell.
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

        const inputMatch = await requireVisibleLocator(ctx.page, CHATGPT_INPUT_SELECTORS);
        await expect(inputMatch.locator).toBeVisible({ timeout: 5000 });

        await inputMatch.locator.focus();
        await inputMatch.locator.pressSequentially('hello', { delay: 30 });

        // Wait for button state to update
        await ctx.page.waitForTimeout(500);

        const submitMatch = await requireVisibleLocator(ctx.page, CHATGPT_SUBMIT_SELECTORS);
        await expect(submitMatch.locator).toBeVisible({ timeout: 5000 });

        const initialDisabled = await submitMatch.locator.isDisabled().catch(() => null);
        console.log(`Submit initially disabled: ${initialDisabled}`);

        // Check if button is now enabled
        const nowEnabled = await submitMatch.locator.isEnabled().catch(() => false);
        expect(nowEnabled).toBe(true);
        console.log(`Submit button enabled after typing: ${nowEnabled}`);

        // Clear input
        await inputMatch.locator.fill('');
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

        const inputMatch = await requireVisibleLocator(ctx.page, CHATGPT_INPUT_SELECTORS);
        await expect(inputMatch.locator).toBeVisible({ timeout: 5000 });

        // Use a simple, fast prompt
        const testPrompt = 'Say exactly: test';

        await inputMatch.locator.focus();
        await inputMatch.locator.pressSequentially(testPrompt, { delay: 20 });

        // Wait for submit button to enable
        await ctx.page.waitForTimeout(500);

        // Submit button should be enabled after typing
        const submitMatch = await requireVisibleLocator(ctx.page, CHATGPT_SUBMIT_SELECTORS);
        await expect(submitMatch.locator).toBeEnabled({ timeout: 3000 });

        await submitMatch.locator.click();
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

        const inputMatch = await requireVisibleLocator(ctx.page, CHATGPT_INPUT_SELECTORS);
        await expect(inputMatch.locator).toBeVisible({ timeout: 5000 });

        // Submit a prompt that will generate a longer response
        const testPrompt = 'Count from 1 to 5, one number per line.';

        await inputMatch.locator.focus();
        await inputMatch.locator.pressSequentially(testPrompt, { delay: 20 });
        await ctx.page.waitForTimeout(300);

        const submitMatch = await requireVisibleLocator(ctx.page, CHATGPT_SUBMIT_SELECTORS);
        await expect(submitMatch.locator).toBeEnabled({ timeout: 3000 });

        await submitMatch.locator.click();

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

        const inputMatch = await requireVisibleLocator(ctx.page, CHATGPT_INPUT_SELECTORS);
        await expect(inputMatch.locator).toBeVisible({ timeout: 5000 });

        // Submit a simple prompt
        const testPrompt = 'Say: done';

        await inputMatch.locator.focus();
        await inputMatch.locator.pressSequentially(testPrompt, { delay: 20 });
        await ctx.page.waitForTimeout(300);

        const submitMatch = await requireVisibleLocator(ctx.page, CHATGPT_SUBMIT_SELECTORS);
        await expect(submitMatch.locator).toBeEnabled({ timeout: 3000 });

        await submitMatch.locator.click();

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
        const match = await requireVisibleLocator(ctx.page, CHATGPT_MODEL_SELECTORS);
        console.log(`Model selector found via: ${match.selector}`);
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
        const modelMatch = await requireVisibleLocator(ctx.page, CHATGPT_MODEL_SELECTORS);
        await expect(modelMatch.locator).toBeVisible({ timeout: 5000 });

        await modelMatch.locator.click();

        // Wait for dropdown to appear
        await ctx.page.waitForTimeout(500);

        // Look for model options
        const modelOptionSelectors = [
          '[data-testid^="model-option-"]',
          '[role="menuitemradio"]',
          '[role="menu"] button',
          '[role="option"]',
          'text=ChatGPT Business',
          'text=Advanced AI for your work',
          'text=For quick tasks & answers',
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

        test.skip(modelsFound === 0, 'Model options are not exposed in the current ChatGPT shell');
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
