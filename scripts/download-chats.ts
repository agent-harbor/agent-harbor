#!/usr/bin/env npx ts-node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Chat history download script for browser automation profiles.
 * Downloads chat conversations from AI services to JSON files.
 *
 * Usage:
 *   npx ts-node scripts/download-chats.ts <service> [options]
 *
 * Services:
 *   chatgpt, claude, gemini, grok
 *
 * Options:
 *   --chat <url>       Download specific chat by URL
 *   --limit <n>        Limit to N most recent chats (default: all)
 *   --output <dir>     Output directory (default: ./chat-exports)
 *   --visible          Show browser window (default: headless)
 *   --debug            Show debug info and save screenshots
 *
 * Examples:
 *   npx ts-node scripts/download-chats.ts claude
 *   npx ts-node scripts/download-chats.ts chatgpt --limit 5
 *   npx ts-node scripts/download-chats.ts claude --chat "https://claude.ai/chat/abc123"
 *   npx ts-node scripts/download-chats.ts claude --visible --debug
 */

import { chromium, type Page, type BrowserContext } from 'playwright';
import * as path from 'path';
import * as os from 'os';
import * as fs from 'fs';
import { execSync } from 'child_process';

// =============================================================================
// Compositor Detection (for nested Wayland compositor support)
// =============================================================================

/**
 * State directory name for persistent compositor (relative to git worktree root).
 */
const COMPOSITOR_STATE_DIR = '.live-test-compositor';

/**
 * Get the git worktree root directory.
 */
function getGitWorktreeRoot(): string {
  try {
    return execSync('git rev-parse --show-toplevel', { encoding: 'utf-8' }).trim();
  } catch {
    return process.cwd();
  }
}

/**
 * Get the compositor state directory for this workspace.
 */
function getCompositorStateDir(): string {
  return path.join(getGitWorktreeRoot(), COMPOSITOR_STATE_DIR);
}

/**
 * Check if a persistent compositor is running for this workspace.
 * First checks PID file, then falls back to checking if the socket exists.
 */
function isPersistentCompositorRunning(): boolean {
  const stateDir = getCompositorStateDir();
  const pidFile = path.join(stateDir, 'compositor.pid');
  const socketFile = path.join(stateDir, 'socket');

  // First try PID-based detection
  if (fs.existsSync(pidFile)) {
    try {
      const pid = parseInt(fs.readFileSync(pidFile, 'utf-8').trim(), 10);
      // Check if process exists (kill with signal 0 doesn't actually kill)
      process.kill(pid, 0);
      return true;
    } catch {
      // PID file exists but process is dead, fall through to socket check
    }
  }

  // Fallback: check if the socket file references an active Wayland socket
  if (fs.existsSync(socketFile)) {
    try {
      const socketName = fs.readFileSync(socketFile, 'utf-8').trim();
      const uid = process.getuid?.() ?? 1000;
      const runtimeDir = process.env.XDG_RUNTIME_DIR || `/run/user/${uid}`;
      const socketPath = path.join(runtimeDir, socketName);
      // Check if the socket file exists (indicates compositor is likely running)
      if (fs.existsSync(socketPath)) {
        return true;
      }
    } catch {
      // Failed to check socket
    }
  }

  return false;
}

/**
 * Get the WAYLAND_DISPLAY for the persistent compositor.
 */
function getPersistentCompositorSocket(): string | null {
  if (!isPersistentCompositorRunning()) {
    return null;
  }

  const socketFile = path.join(getCompositorStateDir(), 'socket');
  if (!fs.existsSync(socketFile)) {
    return null;
  }

  try {
    return fs.readFileSync(socketFile, 'utf-8').trim();
  } catch {
    return null;
  }
}

/**
 * Configure the environment to use the persistent compositor if available.
 * Sets WAYLAND_DISPLAY if a compositor is detected.
 *
 * @returns true if compositor was detected and configured, false otherwise
 */
function configurePersistentCompositor(): boolean {
  // Already configured externally
  if (process.env.LIVE_TESTS_COMPOSITOR_MANAGED === '1') {
    return true;
  }

  const socket = getPersistentCompositorSocket();
  if (socket) {
    process.env.WAYLAND_DISPLAY = socket;
    console.log(`[download-chats] Auto-detected persistent compositor: ${socket}`);
    return true;
  }

  return false;
}

// =============================================================================
// Types
// =============================================================================

interface ServiceConfig {
  name: string;
  url: string;
  chatListUrl?: string;
  chatLinkSelector: string;
  chatUrlPattern: RegExp;
  // For message extraction, we find message containers and extract content
  messageContainerSelector: string;
  userMessageIndicator: string;
  assistantMessageIndicator: string;
  titleSelector?: string;
}

interface ChatMessage {
  role: 'user' | 'assistant';
  content: string;
  timestamp?: string;
}

interface ChatExport {
  metadata: {
    service: string;
    chatId: string;
    title: string;
    url: string;
    exportedAt: string;
    messageCount: number;
  };
  messages: ChatMessage[];
}

interface DownloadOptions {
  service: string;
  chatUrl?: string;
  limit?: number;
  outputDir: string;
  visible: boolean;
  debug: boolean;
}

// =============================================================================
// Service Configurations
// =============================================================================

const PROFILES_BASE = path.join(os.homedir(), '.local/share/agent-browser-profiles');
const DEFAULT_PROFILE = 'default';
const DEFAULT_OUTPUT_DIR = './chat-exports';

// Services with aggressive bot detection need visible mode
const SERVICES_REQUIRING_VISIBLE = ['ChatGPT', 'Claude', 'Gemini', 'Grok'];

const services: Record<string, ServiceConfig> = {
  chatgpt: {
    name: 'ChatGPT',
    url: 'https://chatgpt.com',
    chatLinkSelector: 'a[href^="/c/"]',
    chatUrlPattern: /\/c\/([a-zA-Z0-9-]+)/,
    messageContainerSelector: '[data-message-author-role]',
    userMessageIndicator: '[data-message-author-role="user"]',
    assistantMessageIndicator: '[data-message-author-role="assistant"]',
    titleSelector: 'h1, [data-testid="conversation-title"]',
  },
  claude: {
    name: 'Claude',
    url: 'https://claude.ai',
    chatListUrl: 'https://claude.ai/recents',
    chatLinkSelector: 'main a[href^="/chat/"]',
    chatUrlPattern: /\/chat\/([a-zA-Z0-9-]+)/,
    // Claude uses button groups for message actions
    // User messages have Edit button, assistant messages have feedback buttons
    messageContainerSelector: '[role="group"][aria-label="Message actions"]',
    userMessageIndicator: 'button:has-text("Edit")',
    assistantMessageIndicator: 'button:has-text("Give positive feedback")',
    titleSelector: 'button[aria-label="Conversation options"], h1',
  },
  gemini: {
    name: 'Gemini',
    url: 'https://gemini.google.com',
    chatListUrl: 'https://gemini.google.com/app',
    chatLinkSelector: 'a.conversation, a[class*="conversation"]',
    chatUrlPattern: /\/app\/([a-zA-Z0-9]+)/,
    messageContainerSelector: 'user-query, model-response',
    userMessageIndicator: 'user-query',
    assistantMessageIndicator: 'model-response',
    titleSelector: 'button[aria-label*="conversation"] div, button[aria-label*="menu"] div',
  },
  grok: {
    name: 'Grok',
    url: 'https://grok.com',
    chatLinkSelector: 'a[href^="/c/"]',
    chatUrlPattern: /\/c\/([a-zA-Z0-9-]+)/,
    messageContainerSelector: 'button[aria-label="Edit"], button[aria-label="Like"]',
    userMessageIndicator: 'button[aria-label="Edit"]',
    assistantMessageIndicator: 'button[aria-label="Like"]',
    titleSelector: 'h1',
  },
  deepseek: {
    name: 'DeepSeek',
    url: 'https://chat.deepseek.com',
    chatLinkSelector: 'a[href*="/chat/"]',
    chatUrlPattern: /\/chat\/([a-zA-Z0-9-]+)/,
    messageContainerSelector: 'div[class*="message"], div[data-role]',
    userMessageIndicator: 'TBD',
    assistantMessageIndicator: 'TBD',
    titleSelector: 'h1, div[class*="title"]',
  },
  kimi: {
    name: 'Kimi',
    url: 'https://kimi.moonshot.cn',
    chatLinkSelector: 'a[href*="/chat/"]',
    chatUrlPattern: /\/chat\/([a-zA-Z0-9-]+)/,
    messageContainerSelector: 'div[class*="message"], div[data-role]',
    userMessageIndicator: 'TBD',
    assistantMessageIndicator: 'TBD',
    titleSelector: 'h1, div[class*="title"]',
  },
  chatzai: {
    name: 'ChatZAI',
    url: 'https://chat.z.ai',
    chatLinkSelector: 'a[href*="/chat/"], a[href*="/c/"]',
    chatUrlPattern: /\/(chat|c)\/([a-zA-Z0-9-]+)/,
    messageContainerSelector: 'div[class*="message"], div[data-role]',
    userMessageIndicator: 'TBD',
    assistantMessageIndicator: 'TBD',
    titleSelector: 'h1, div[class*="title"]',
  },
};

// =============================================================================
// Utility Functions
// =============================================================================

function getArg(name: string): string | undefined {
  const idx = process.argv.indexOf(name);
  if (idx !== -1 && idx + 1 < process.argv.length) {
    return process.argv[idx + 1];
  }
  return undefined;
}

function hasArg(name: string): boolean {
  return process.argv.includes(name);
}

function slugify(text: string): string {
  return text
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .substring(0, 50);
}

function log(message: string, options: DownloadOptions): void {
  if (options.debug) {
    console.log(`  [debug] ${message}`);
  }
}

// =============================================================================
// Browser Management
// =============================================================================

async function launchBrowser(options: DownloadOptions): Promise<BrowserContext> {
  // Auto-detect and configure persistent compositor if running
  configurePersistentCompositor();

  const profilePath = path.join(PROFILES_BASE, DEFAULT_PROFILE, 'browsers/chromium');

  if (!fs.existsSync(profilePath)) {
    throw new Error(`Profile directory not found: ${profilePath}. Run login setup first.`);
  }

  const chromiumPath =
    process.env.CHROMIUM_PATH || execSync('which chromium', { encoding: 'utf-8' }).trim();

  const serviceName = services[options.service]?.name || options.service;
  const requiresVisible = SERVICES_REQUIRING_VISIBLE.includes(serviceName);
  const headless = options.visible ? false : !requiresVisible;

  log(`Launching browser (headless: ${headless})`, options);

  return chromium.launchPersistentContext(profilePath, {
    headless,
    executablePath: chromiumPath,
    timeout: 60000,
    args: [
      '--disable-blink-features=AutomationControlled',
      '--disable-features=AutomationControlled',
      '--no-first-run',
      '--disable-infobars',
    ],
    ignoreDefaultArgs: ['--enable-automation'],
    viewport: { width: 1280, height: 720 },
  });
}

// =============================================================================
// Infinite Scroll Support
// =============================================================================

/**
 * Scroll an element to load more content via infinite scroll.
 * Keeps scrolling until no new content appears or max iterations reached.
 *
 * @param page - Playwright page
 * @param scrollContainerSelector - CSS selector for the scrollable container (or null for window)
 * @param contentSelector - CSS selector for content items to count
 * @param options - Download options for logging
 * @param maxIterations - Maximum scroll iterations (default: 50)
 * @param scrollDelay - Delay between scrolls in ms (default: 1500)
 * @returns Final count of content items
 */
async function scrollToLoadAll(
  page: Page,
  scrollContainerSelector: string | null,
  contentSelector: string,
  options: DownloadOptions,
  maxIterations: number = 50,
  scrollDelay: number = 1500,
): Promise<number> {
  let previousCount = 0;
  let stableIterations = 0;
  const stableThreshold = 3; // Stop after 3 iterations with no new content

  for (let i = 0; i < maxIterations; i++) {
    const currentCount = await page.locator(contentSelector).count();

    if (currentCount === previousCount) {
      stableIterations++;
      if (stableIterations >= stableThreshold) {
        log(`Scroll complete: no new content after ${stableThreshold} iterations`, options);
        break;
      }
    } else {
      stableIterations = 0;
      log(`Scroll ${i + 1}: found ${currentCount} items (was ${previousCount})`, options);
    }

    previousCount = currentCount;

    // Scroll the container or window
    if (scrollContainerSelector) {
      await page.evaluate(`
        (() => {
          const container = document.querySelector('${scrollContainerSelector}');
          if (container) {
            container.scrollTop = container.scrollHeight;
          }
        })()
      `);
    } else {
      await page.evaluate(`window.scrollTo(0, document.body.scrollHeight)`);
    }

    await page.waitForTimeout(scrollDelay);
  }

  return previousCount;
}

/**
 * Scroll to top of a chat to ensure we start from the beginning,
 * then scroll down to load all messages.
 */
async function scrollChatToLoadAllMessages(
  page: Page,
  config: ServiceConfig,
  options: DownloadOptions,
): Promise<void> {
  // First scroll to top to load oldest messages (some services load from bottom)
  log('Scrolling to top of chat...', options);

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
      log(`Scroll up ${i + 1}: height ${scrollHeight}`, options);
    }

    previousHeight = scrollHeight;
    await page.waitForTimeout(1000);
  }

  // Now scroll down to ensure all messages are loaded
  log('Scrolling down through chat...', options);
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
      log(`Scroll down ${i + 1}: height ${scrollHeight}`, options);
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

// =============================================================================
// Chat Listing
// =============================================================================

/**
 * Get the scrollable container selector for the chat list sidebar.
 */
function getChatListScrollContainer(config: ServiceConfig): string | null {
  switch (config.name) {
    case 'Claude':
      // Claude's sidebar with chat list
      return 'nav[aria-label="Sidebar"]';
    case 'ChatGPT':
      // ChatGPT's sidebar
      return 'nav';
    case 'Gemini':
      // Gemini's sidebar (uses custom element bard-sidenav)
      return 'bard-sidenav';
    case 'Grok':
      return 'nav';
    default:
      return null;
  }
}

async function listChats(
  page: Page,
  config: ServiceConfig,
  options: DownloadOptions,
): Promise<string[]> {
  const listUrl = config.chatListUrl || config.url;
  log(`Navigating to chat list: ${listUrl}`, options);

  // Gemini has continuous network activity, use domcontentloaded instead
  const waitUntil = config.name === 'Gemini' ? 'domcontentloaded' : 'networkidle';
  await page.goto(listUrl, { waitUntil, timeout: 60000 });
  await page.waitForTimeout(5000); // Wait for hydration

  // For services with sidebars that need expansion (like Gemini)
  if (config.name === 'Gemini') {
    try {
      const menuButton = page.locator('button[aria-label="Main menu"]');
      if (await menuButton.isVisible({ timeout: 3000 })) {
        await menuButton.click();
        await page.waitForTimeout(2000);
      }
    } catch {
      // Menu already open or not needed
    }
  }

  // Grok: Click "See all" to open command menu with full history
  if (config.name === 'Grok') {
    try {
      log('Clicking "See all" to open full history...', options);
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
      log('Command menu opened', options);

      // Scroll the command menu dialog to load all chats (lazy loading)
      if (!options.limit) {
        log('Loading full chat history via infinite scroll in command menu...', options);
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
          log(`Scroll error: ${scrollResult.error}`, options);
        } else if (scrollResult.success) {
          log(
            `Loaded ${scrollResult.finalLinks} chats after ${scrollResult.iterations} scroll iterations`,
            options,
          );
        }
      }
    } catch (error) {
      log(`Failed to open/scroll command menu: ${error}`, options);
      // Fall through to regular link extraction
    }
  }

  // Scroll the chat list to load all chats (infinite scroll)
  if (!options.limit && config.name !== 'Grok') {
    log('Loading full chat history (scrolling to load all)...', options);
    const scrollContainer = getChatListScrollContainer(config);
    await scrollToLoadAll(page, scrollContainer, config.chatLinkSelector, options);
  }

  const chatLinks = page.locator(config.chatLinkSelector);
  const count = await chatLinks.count();
  log(`Found ${count} chat links`, options);

  const urls: string[] = [];
  const limit = options.limit || count;

  for (let i = 0; i < Math.min(count, limit); i++) {
    const href = await chatLinks.nth(i).getAttribute('href');
    if (href && config.chatUrlPattern.test(href)) {
      // Skip the "new chat" link for Claude
      if (href === '/app' || href === '/new') continue;

      const fullUrl = href.startsWith('http') ? href : `${config.url}${href}`;
      urls.push(fullUrl);
    }
  }

  // Grok: Close the command menu dialog if it's open
  if (config.name === 'Grok') {
    try {
      await page.keyboard.press('Escape');
      await page.waitForTimeout(500);
    } catch {
      // Dialog already closed or not present
    }
  }

  log(`Collected ${urls.length} chat URLs`, options);
  return urls;
}

// =============================================================================
// Message Extraction
// =============================================================================

async function extractChatGPTMessages(
  page: Page,
  options: DownloadOptions,
): Promise<ChatMessage[]> {
  const messages: ChatMessage[] = [];

  const messageElements = page.locator('[data-message-author-role]');
  const count = await messageElements.count();
  log(`Found ${count} message elements`, options);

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

async function extractClaudeMessages(page: Page, options: DownloadOptions): Promise<ChatMessage[]> {
  // Claude's messages are structured with "Message actions" groups containing buttons
  // User messages have Edit button, assistant messages have feedback buttons
  // The message content is in sibling elements within the same parent container
  //
  // DOM structure example:
  //   <div> (parent container)
  //     <p>Message content...</p>
  //     <div role="group" aria-label="Message actions">
  //       <button>Edit</button>  (for user) or <button>Give positive feedback</button> (for assistant)
  //     </div>
  //   </div>

  // First, debug what elements exist on the page
  if (options.debug) {
    const debugInfo = await page.evaluate(`
      (() => {
        const info = {
          actionGroups: document.querySelectorAll('[role="group"][aria-label="Message actions"]').length,
          allGroups: document.querySelectorAll('[role="group"]').length,
          allButtons: document.querySelectorAll('button').length,
          // Claude uses aria-label on buttons, not textContent
          editButtonsByAriaLabel: Array.from(document.querySelectorAll('button')).filter(b => (b.getAttribute('aria-label') || '').includes('Edit')).length,
          feedbackButtonsByAriaLabel: Array.from(document.querySelectorAll('button')).filter(b => (b.getAttribute('aria-label') || '').includes('Give positive feedback')).length,
          // Check for different aria-label patterns
          groupAriaLabels: Array.from(document.querySelectorAll('[role="group"]')).map(g => g.getAttribute('aria-label')).filter(Boolean).slice(0, 10),
        };
        return info;
      })()
    `);
    console.log('  [debug] DOM analysis:', JSON.stringify(debugInfo, null, 2));
  }

  // Use page.evaluate with inline function to run JavaScript in browser context
  // This avoids TypeScript compilation issues with DOM types
  const messages = (await page.evaluate(`
    (() => {
      const results = [];

      // Find all message action groups
      const actionGroups = document.querySelectorAll('[role="group"][aria-label="Message actions"]');

      actionGroups.forEach((group, index) => {
        // Determine message type by checking buttons inside
        // Note: Claude uses aria-label attributes on buttons, not textContent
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

  log(`Found ${messages.length} messages via DOM traversal`, options);

  // Convert to ChatMessage format (without index)
  return messages.map(({ role, content }) => ({ role, content }));
}

async function extractGeminiMessages(page: Page, options: DownloadOptions): Promise<ChatMessage[]> {
  // Gemini uses custom elements: user-query and model-response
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

  log(`Found ${messagesData.length} messages via custom elements`, options);

  // Convert to ChatMessage format (without index)
  return messagesData.map(({ role, content }) => ({ role, content }));
}

async function extractGrokMessages(page: Page, options: DownloadOptions): Promise<ChatMessage[]> {
  // Grok uses Edit buttons for user messages and Like buttons for assistant messages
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

  log(`Found ${messagesData.length} messages via button proximity detection`, options);

  // Convert to ChatMessage format (without index)
  return messagesData.map(({ role, content }) => ({ role, content }));
}

async function extractDeepSeekMessages(
  page: Page,
  options: DownloadOptions,
): Promise<ChatMessage[]> {
  // TODO: Discover DeepSeek's message structure via Playwright MCP
  // Expected patterns to look for:
  // - User message containers (articles, divs with data-role="user", etc.)
  // - Assistant message containers (articles, divs with data-role="assistant", etc.)
  // - Button proximity (Edit for user, Copy/Like/Thumbs up for assistant)
  // - Custom elements or class names

  const messagesData = (await page.evaluate(`
    (() => {
      const messages = [];

      // TODO: Replace with actual selectors discovered via investigation
      // Example patterns:
      // const userMessages = document.querySelectorAll('[data-role="user"]');
      // const assistantMessages = document.querySelectorAll('[data-role="assistant"]');

      // Placeholder: Generic message extraction
      const articles = document.querySelectorAll('article, [role="article"]');
      articles.forEach((article, i) => {
        const text = article.textContent?.trim();
        if (text && text.length > 0) {
          // TODO: Determine role from DOM attributes or button proximity
          const role = i % 2 === 0 ? 'user' : 'assistant';
          messages.push({ role, content: text, index: i });
        }
      });

      return messages;
    })()
  `)) as Array<{ index: number; role: 'user' | 'assistant'; content: string }>;

  log(`Found ${messagesData.length} messages (DeepSeek - using placeholder extraction)`, options);
  return messagesData.map(({ role, content }) => ({ role, content }));
}

async function extractKimiMessages(page: Page, options: DownloadOptions): Promise<ChatMessage[]> {
  // TODO: Discover Kimi's message structure via Playwright MCP
  // Kimi is a Chinese service with long-context capabilities
  // Expected patterns to look for:
  // - User message containers
  // - Assistant message containers (may have special indicators for long responses)
  // - Button proximity patterns
  // - Handle Chinese character encoding

  const messagesData = (await page.evaluate(`
    (() => {
      const messages = [];

      // TODO: Replace with actual selectors discovered via investigation
      // Look for similar patterns to other chat services

      // Placeholder: Generic message extraction
      const articles = document.querySelectorAll('article, [role="article"]');
      articles.forEach((article, i) => {
        const text = article.textContent?.trim();
        if (text && text.length > 0) {
          // TODO: Determine role from DOM attributes or button proximity
          const role = i % 2 === 0 ? 'user' : 'assistant';
          messages.push({ role, content: text, index: i });
        }
      });

      return messages;
    })()
  `)) as Array<{ index: number; role: 'user' | 'assistant'; content: string }>;

  log(`Found ${messagesData.length} messages (Kimi - using placeholder extraction)`, options);
  return messagesData.map(({ role, content }) => ({ role, content }));
}

async function extractChatZAIMessages(
  page: Page,
  options: DownloadOptions,
): Promise<ChatMessage[]> {
  // TODO: Discover chat.z.ai's message structure via Playwright MCP
  // Expected patterns to look for:
  // - User message containers
  // - Assistant message containers
  // - Button proximity patterns
  // - Service-specific features or UI elements

  const messagesData = (await page.evaluate(`
    (() => {
      const messages = [];

      // TODO: Replace with actual selectors discovered via investigation

      // Placeholder: Generic message extraction
      const articles = document.querySelectorAll('article, [role="article"]');
      articles.forEach((article, i) => {
        const text = article.textContent?.trim();
        if (text && text.length > 0) {
          // TODO: Determine role from DOM attributes or button proximity
          const role = i % 2 === 0 ? 'user' : 'assistant';
          messages.push({ role, content: text, index: i });
        }
      });

      return messages;
    })()
  `)) as Array<{ index: number; role: 'user' | 'assistant'; content: string }>;

  log(`Found ${messagesData.length} messages (ChatZAI - using placeholder extraction)`, options);
  return messagesData.map(({ role, content }) => ({ role, content }));
}

async function extractMessages(
  page: Page,
  config: ServiceConfig,
  options: DownloadOptions,
): Promise<ChatMessage[]> {
  switch (config.name) {
    case 'ChatGPT':
      return extractChatGPTMessages(page, options);
    case 'Claude':
      return extractClaudeMessages(page, options);
    case 'Gemini':
      return extractGeminiMessages(page, options);
    case 'Grok':
      return extractGrokMessages(page, options);
    case 'DeepSeek':
      return extractDeepSeekMessages(page, options);
    case 'Kimi':
      return extractKimiMessages(page, options);
    case 'ChatZAI':
      return extractChatZAIMessages(page, options);
    default:
      throw new Error(`Unknown service: ${config.name}`);
  }
}

// =============================================================================
// Chat Loading and Export
// =============================================================================

async function loadAndExportChat(
  page: Page,
  chatUrl: string,
  config: ServiceConfig,
  options: DownloadOptions,
): Promise<ChatExport | null> {
  log(`Loading chat: ${chatUrl}`, options);

  try {
    // Gemini has continuous network activity, use domcontentloaded instead
    const waitUntil = config.name === 'Gemini' ? 'domcontentloaded' : 'networkidle';
    await page.goto(chatUrl, { waitUntil, timeout: 60000 });
    await page.waitForTimeout(5000); // Wait for hydration

    // Extract chat ID from URL
    const match = chatUrl.match(config.chatUrlPattern);
    const chatId = match ? match[1] : 'unknown';

    // Try to extract title
    let title = 'Untitled Chat';
    if (config.titleSelector) {
      try {
        const titleElement = page.locator(config.titleSelector).first();
        const titleText = await titleElement.textContent({ timeout: 3000 });
        if (titleText) {
          title = titleText.trim();
        }
      } catch {
        // Title not found, use default
      }
    }

    log(`Chat title: ${title}`, options);

    // Scroll through the chat to load all messages (handles lazy loading / infinite scroll)
    await scrollChatToLoadAllMessages(page, config, options);

    // Extract messages
    const messages = await extractMessages(page, config, options);
    log(`Extracted ${messages.length} messages`, options);

    if (options.debug) {
      const screenshotPath = `/tmp/download-${config.name.toLowerCase()}-${chatId}.png`;
      await page.screenshot({ path: screenshotPath });
      log(`Screenshot saved: ${screenshotPath}`, options);
    }

    return {
      metadata: {
        service: config.name.toLowerCase(),
        chatId,
        title,
        url: chatUrl,
        exportedAt: new Date().toISOString(),
        messageCount: messages.length,
      },
      messages,
    };
  } catch (error) {
    console.error(`Failed to load chat ${chatUrl}:`, error);
    return null;
  }
}

function saveChat(chat: ChatExport, options: DownloadOptions): string {
  // Ensure output directory exists
  if (!fs.existsSync(options.outputDir)) {
    fs.mkdirSync(options.outputDir, { recursive: true });
  }

  const filename = `${chat.metadata.service}_${chat.metadata.chatId}_${slugify(chat.metadata.title)}.json`;
  const filepath = path.join(options.outputDir, filename);

  fs.writeFileSync(filepath, JSON.stringify(chat, null, 2));
  return filepath;
}

// =============================================================================
// Main Download Flow
// =============================================================================

async function downloadChats(options: DownloadOptions): Promise<void> {
  const config = services[options.service];
  if (!config) {
    console.error(`Unknown service: ${options.service}`);
    console.log(`Available services: ${Object.keys(services).join(', ')}`);
    process.exit(1);
  }

  console.log(`\nDownloading chats from ${config.name}...`);
  console.log(`Output directory: ${options.outputDir}\n`);

  let context: BrowserContext | null = null;

  try {
    context = await launchBrowser(options);
    const page = await context.newPage();

    let chatUrls: string[];

    if (options.chatUrl) {
      // Download specific chat
      chatUrls = [options.chatUrl];
    } else {
      // List and download all chats
      chatUrls = await listChats(page, config, options);
    }

    if (chatUrls.length === 0) {
      console.log('No chats found to download.');
      return;
    }

    console.log(`Found ${chatUrls.length} chat(s) to download.\n`);

    let successCount = 0;
    let failCount = 0;

    for (let i = 0; i < chatUrls.length; i++) {
      const url = chatUrls[i];
      process.stdout.write(`[${i + 1}/${chatUrls.length}] Downloading... `);

      const chat = await loadAndExportChat(page, url, config, options);

      if (chat && chat.messages.length > 0) {
        const filepath = saveChat(chat, options);
        console.log(`Saved: ${path.basename(filepath)} (${chat.messages.length} messages)`);
        successCount++;
      } else if (chat) {
        console.log(`Skipped: No messages found`);
        failCount++;
      } else {
        console.log(`Failed: Could not load chat`);
        failCount++;
      }
    }

    console.log(`\n--- Summary ---`);
    console.log(`Downloaded: ${successCount}/${chatUrls.length}`);
    if (failCount > 0) {
      console.log(`Failed: ${failCount}`);
    }
    console.log(`Output: ${options.outputDir}`);
  } finally {
    if (context) {
      await context.close();
    }
  }
}

// =============================================================================
// Main Entry Point
// =============================================================================

async function main(): Promise<void> {
  // Parse service argument (first positional arg)
  const service = process.argv[2];

  if (!service || service.startsWith('-')) {
    console.log('Usage: npx ts-node scripts/download-chats.ts <service> [options]');
    console.log('');
    console.log('Services: chatgpt, claude, gemini, grok');
    console.log('');
    console.log('Options:');
    console.log('  --chat <url>     Download specific chat by URL');
    console.log('  --limit <n>      Limit to N most recent chats');
    console.log('  --output <dir>   Output directory (default: ./chat-exports)');
    console.log('  --visible        Show browser window');
    console.log('  --debug          Show debug info and screenshots');
    console.log('');
    console.log('Examples:');
    console.log('  npx ts-node scripts/download-chats.ts claude');
    console.log('  npx ts-node scripts/download-chats.ts chatgpt --limit 5');
    console.log(
      '  npx ts-node scripts/download-chats.ts claude --chat "https://claude.ai/chat/abc123"',
    );
    process.exit(0);
  }

  const options: DownloadOptions = {
    service: service.toLowerCase(),
    chatUrl: getArg('--chat'),
    limit: getArg('--limit') ? parseInt(getArg('--limit')!, 10) : undefined,
    outputDir: getArg('--output') || DEFAULT_OUTPUT_DIR,
    visible: hasArg('--visible'),
    debug: hasArg('--debug'),
  };

  await downloadChats(options);
}

main().catch(error => {
  console.error('Error:', error);
  process.exit(1);
});
