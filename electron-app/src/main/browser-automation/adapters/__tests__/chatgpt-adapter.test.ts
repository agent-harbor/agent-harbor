/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for ChatGptAdapter.
 * Tests login verification against mock ChatGPT pages.
 */

import { test, expect } from '@playwright/test';
import type { Frame, ElementHandle, Page, Browser, BrowserContext } from 'playwright';
import { chromium } from 'playwright';
import { ChatGptAdapter } from '../chatgpt/index.js';
import { ChatFeature, MessageRole } from '../types.js';
import { ChatError } from '../errors.js';
import type { PlaywrightManager } from '../../playwright-manager.js';
import * as http from 'http';
import type { IncomingMessage, ServerResponse } from 'http';
import type { AddressInfo } from 'net';

/**
 * Interface for mock server.
 */
interface MockServer {
  server: http.Server;
  port: number;
  close: () => Promise<void>;
}

/**
 * Configuration for ChatGPT mock page.
 */
interface ChatGptConfig {
  loggedIn: boolean;
  username: string;
  chats: number;
}

/**
 * Configuration for ChatGPT chat page with messages.
 */
interface ChatGptChatPageConfig {
  chatId: string;
  messages: number;
  loggedIn: boolean;
  username: string;
}

/**
 * Parse ChatGPT config from URL query params.
 */
function parseChatGptConfig(urlString: string): ChatGptConfig {
  const url = new URL(urlString, 'http://localhost');
  const params = url.searchParams;
  return {
    loggedIn: params.get('logged_in') !== 'false',
    username: params.get('username') ?? 'TestUser',
    chats: parseInt(params.get('chats') ?? '2', 10),
  };
}

/**
 * Parse ChatGPT chat page config from URL path and query params.
 */
function parseChatGptChatPageConfig(urlString: string): ChatGptChatPageConfig {
  const url = new URL(urlString, 'http://localhost');
  const params = url.searchParams;
  // Extract chat ID from URL path: /c/{chatId}
  const pathMatch = url.pathname.match(/\/c\/([^/?#]+)/);
  const chatId = pathMatch ? pathMatch[1] : 'unknown';
  return {
    chatId,
    messages: parseInt(params.get('messages') ?? '2', 10),
    loggedIn: params.get('logged_in') !== 'false',
    username: params.get('username') ?? 'TestUser',
  };
}

/**
 * Generate mock chat items for the sidebar.
 * Creates chat item links with proper selectors and deterministic UUIDs.
 */
function generateChatItems(count: number): string {
  if (count <= 0) {
    return '';
  }

  const items: string[] = [];
  for (let i = 1; i <= count; i++) {
    const uuid = `chat-uuid-${i}`;
    const title = `Chat ${i} Title`;
    items.push(`<a href="/c/${uuid}" data-testid="conversation-item">${title}</a>`);
  }
  return items.join('\n');
}

/**
 * Generate mock chat messages for the chat page.
 * Creates message pairs (user + assistant) with proper selectors.
 */
function generateChatMessages(count: number): string {
  if (count <= 0) {
    return '';
  }

  const messages: string[] = [];
  for (let i = 1; i <= count; i++) {
    // User message
    messages.push(
      `<div class="message" data-message-author-role="user" data-message-id="user-msg-${i}">User message ${i}: This is a test question.</div>`,
    );
    // Assistant message
    messages.push(
      `<div class="message" data-message-author-role="assistant" data-message-id="assistant-msg-${i}">Assistant response ${i}: This is a test answer.</div>`,
    );
  }
  return messages.join('\n');
}

/**
 * Generate ChatGPT mock page HTML.
 */
function chatGptPageHtml(config: ChatGptConfig): string {
  const authSection = config.loggedIn
    ? `<button data-testid="profile-button" aria-label="Open profile menu">
        <img alt="User avatar" src="" />
        <span>${config.username}</span>
      </button>`
    : `<button data-testid="login-button">Log in</button>
       <button>Sign up</button>`;

  const chatItemsHtml = config.loggedIn ? generateChatItems(config.chats) : '';

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>ChatGPT</title></head>
<body>
  <header>
    <div class="logo">ChatGPT</div>
    <div class="auth-buttons">${authSection}</div>
  </header>
  ${
    config.loggedIn
      ? `
  <nav aria-label="Chat history" data-testid="chat-history">
    <button data-testid="new-chat-button">+ New chat</button>
    ${chatItemsHtml}
  </nav>`
      : ''
  }
  <main>
    <div id="messages" data-testid="response-container"></div>
    <textarea id="prompt-textarea" data-testid="prompt-textarea" placeholder="Message ChatGPT..."></textarea>
    <button id="send-button" data-testid="send-button" aria-label="Send">Send</button>
    <button id="stop-button" data-testid="stop-button" aria-label="Stop" style="display:none">Stop</button>
  </main>
  <script>
    (function() {
      var newChatBtn = document.querySelector('[data-testid="new-chat-button"]');
      if (newChatBtn) {
        newChatBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var messagesContainer = document.getElementById('messages');
          if (messagesContainer) { messagesContainer.innerHTML = ''; }
          var promptTextarea = document.getElementById('prompt-textarea');
          if (promptTextarea) { promptTextarea.value = ''; }
          window.history.pushState({}, '', '/chatgpt');
        });
      }
    })();
  </script>
</body>
</html>`;
}

/**
 * Generate ChatGPT chat page HTML with messages.
 */
function chatGptChatPageHtml(config: ChatGptChatPageConfig): string {
  const authSection = config.loggedIn
    ? `<button data-testid="profile-button" aria-label="Open profile menu">
        <img alt="User avatar" src="" />
        <span>${config.username}</span>
      </button>`
    : `<button data-testid="login-button">Log in</button>
       <button>Sign up</button>`;

  const chatTitle = `Chat ${config.chatId}`;
  const messagesHtml = generateChatMessages(config.messages);

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>${chatTitle} | ChatGPT</title></head>
<body>
  <header>
    <div class="logo">ChatGPT</div>
    <div class="auth-buttons">${authSection}</div>
  </header>
  ${
    config.loggedIn
      ? `
  <nav aria-label="Chat history" data-testid="chat-history">
    <button data-testid="new-chat-button">+ New chat</button>
  </nav>`
      : ''
  }
  <main>
    <h1>${chatTitle}</h1>
    <div id="messages" data-testid="response-container">
      ${messagesHtml}
    </div>
    <textarea id="prompt-textarea" data-testid="prompt-textarea" placeholder="Message ChatGPT..."></textarea>
    <button id="send-button" data-testid="send-button" aria-label="Send">Send</button>
    <button id="stop-button" data-testid="stop-button" aria-label="Stop" style="display:none">Stop</button>
  </main>
  <script>
    (function() {
      var newChatBtn = document.querySelector('[data-testid="new-chat-button"]');
      if (newChatBtn) {
        newChatBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var messagesContainer = document.getElementById('messages');
          if (messagesContainer) { messagesContainer.innerHTML = ''; }
          var promptTextarea = document.getElementById('prompt-textarea');
          if (promptTextarea) { promptTextarea.value = ''; }
          var titleEl = document.querySelector('main h1');
          if (titleEl) { titleEl.textContent = 'New chat'; }
          window.history.pushState({}, '', '/chatgpt');
        });
      }
    })();
  </script>
</body>
</html>`;
}

/**
 * Start a minimal mock server for ChatGPT testing.
 */
function startMockServer(port = 0): Promise<MockServer> {
  const server = http.createServer((req: IncomingMessage, res: ServerResponse) => {
    const url = req.url || '/';
    // Chat page with messages: /c/{chatId} - must be checked before /chatgpt
    if (url.match(/^\/c\/[^/?#]+/)) {
      const config = parseChatGptChatPageConfig(url);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(chatGptChatPageHtml(config));
      return;
    }
    if (url.startsWith('/chatgpt')) {
      const config = parseChatGptConfig(url);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(chatGptPageHtml(config));
      return;
    }
    res.writeHead(404);
    res.end('Not found');
  });

  return new Promise(resolve => {
    server.listen(port, () => {
      const info = server.address() as AddressInfo;
      resolve({
        server,
        port: info.port,
        close: () =>
          new Promise<void>((resolveClose, reject) => {
            server.close(err => (err ? reject(err) : resolveClose()));
          }),
      });
    });
  });
}

/**
 * Create a mock PlaywrightManager for testing.
 * The ChatGptAdapter only needs the PlaywrightManager for its constructor,
 * and doesn't use any methods in the tests below.
 */
function createMockPlaywrightManager(): PlaywrightManager {
  return {} as PlaywrightManager;
}

/**
 * Create a mock Frame for testing selector methods.
 */
function createMockFrame(elementMap: Map<string, ElementHandle | null> = new Map()): Frame {
  return {
    $: async (sel: string) => elementMap.get(sel) ?? null,
    $$: async (sel: string) => {
      const el = elementMap.get(sel);
      return el ? [el] : [];
    },
    goto: async () => null,
    waitForLoadState: async () => {},
    waitForSelector: async () => null,
  } as unknown as Frame;
}

/**
 * Create a mock ElementHandle with optional text content.
 */
function createMockElement(id: string = 'mock-element', textContent?: string): ElementHandle {
  return {
    id,
    evaluate: async () => null,
    focus: async () => {},
    fill: async () => {},
    click: async () => {},
    isVisible: async () => true,
    textContent: async () => textContent ?? null,
    getAttribute: async () => null,
  } as unknown as ElementHandle;
}

test.describe('ChatGptAdapter - Properties', () => {
  test('has correct serviceId', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    expect(adapter.serviceId).toBe('chatgpt');
  });

  test('has correct displayName', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    expect(adapter.displayName).toBe('ChatGPT');
  });

  test('has correct primaryUrl', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    expect(adapter.primaryUrl).toBe('https://chatgpt.com');
  });

  test('supports expected features', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());

    // Features that should be supported
    expect(adapter.supports(ChatFeature.WebSearch)).toBe(true);
    expect(adapter.supports(ChatFeature.FileUpload)).toBe(true);
    expect(adapter.supports(ChatFeature.VoiceInput)).toBe(true);
    expect(adapter.supports(ChatFeature.ModelSelection)).toBe(true);
    expect(adapter.supports(ChatFeature.ChatHistory)).toBe(true);
    expect(adapter.supports(ChatFeature.ChatExport)).toBe(true);
    expect(adapter.supports(ChatFeature.ChatSharing)).toBe(true);

    // Features that should NOT be supported (Plus/Pro tier)
    expect(adapter.supports(ChatFeature.ExtendedThinking)).toBe(false);
    expect(adapter.supports(ChatFeature.DeepResearch)).toBe(false);
    expect(adapter.supports(ChatFeature.AgentMode)).toBe(false);
    expect(adapter.supports(ChatFeature.CodeExecution)).toBe(false);
    expect(adapter.supports(ChatFeature.ImageGeneration)).toBe(false);
  });

  test('supportedFeatures returns correct set', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const features = adapter.supportedFeatures();

    expect(features.has(ChatFeature.WebSearch)).toBe(true);
    expect(features.has(ChatFeature.FileUpload)).toBe(true);
    expect(features.has(ChatFeature.ModelSelection)).toBe(true);
    expect(features.size).toBe(7);
  });

  test('availableModels returns expected models', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const models = adapter.availableModels();

    expect(models.length).toBe(4);

    // Check GPT-4o (free)
    const gpt4o = models.find(m => m.id === 'gpt-4o');
    expect(gpt4o).toBeDefined();
    expect(gpt4o!.displayName).toBe('GPT-4o');
    expect(gpt4o!.requiresPaid).toBe(false);

    // Check GPT-4o-mini (free)
    const gpt4oMini = models.find(m => m.id === 'gpt-4o-mini');
    expect(gpt4oMini).toBeDefined();
    expect(gpt4oMini!.displayName).toBe('GPT-4o mini');
    expect(gpt4oMini!.requiresPaid).toBe(false);

    // Check o1 (paid, with ExtendedThinking)
    const o1 = models.find(m => m.id === 'o1');
    expect(o1).toBeDefined();
    expect(o1!.displayName).toBe('o1');
    expect(o1!.requiresPaid).toBe(true);
    expect(o1!.modelFeatures.has(ChatFeature.ExtendedThinking)).toBe(true);

    // Check o3 (paid, with ExtendedThinking)
    const o3 = models.find(m => m.id === 'o3');
    expect(o3).toBeDefined();
    expect(o3!.displayName).toBe('o3');
    expect(o3!.requiresPaid).toBe(true);
    expect(o3!.modelFeatures.has(ChatFeature.ExtendedThinking)).toBe(true);
  });
});

test.describe('ChatGptAdapter - Selectors', () => {
  test('inputSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const selector = adapter.inputSelector();

    expect(selector.primary).toBe('[data-testid="prompt-textarea"]');
    expect(selector.fallbacks.length).toBeGreaterThan(0);
  });

  test('submitSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const selector = adapter.submitSelector();

    expect(selector.primary).toBe('[data-testid="send-button"]');
    expect(selector.fallbacks.length).toBeGreaterThan(0);
  });

  test('stopSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const selector = adapter.stopSelector();

    expect(selector).not.toBeNull();
    expect(selector!.primary).toBe('[data-testid="stop-button"]');
  });

  test('responseContainerSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const selector = adapter.responseContainerSelector();

    expect(selector.primary).toBe('[data-message-author-role="assistant"]');
  });

  test('sidebarSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const selector = adapter.sidebarSelector();

    expect(selector.primary).toBe('nav[aria-label="Chat history"]');
  });

  test('newChatSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const selector = adapter.newChatSelector();

    expect(selector.primary).toBe('[data-testid="new-chat-button"]');
  });
});

test.describe('ChatGptAdapter - verifyLogin with mock Frame', () => {
  test('returns authenticated when profile button is present', async () => {
    const mockElement = createMockElement('profile-btn', 'TestUser');
    const mockFrame = createMockFrame(new Map([[`[data-testid="profile-button"]`, mockElement]]));

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('authenticated');
  });

  test('returns authenticated when user avatar is present', async () => {
    const mockElement = createMockElement('avatar');
    const mockFrame = createMockFrame(new Map([[`img[alt*="User"]`, mockElement]]));

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('authenticated');
  });

  test('returns not_authenticated when login button is present', async () => {
    const mockElement = createMockElement('login-btn');
    const mockFrame = createMockFrame(new Map([[`[data-testid="login-button"]`, mockElement]]));

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('not_authenticated');
  });

  test('returns not_authenticated when sign up button is present', async () => {
    const mockElement = createMockElement('signup-btn');
    const mockFrame = createMockFrame(new Map([[`button:has-text("Sign up")`, mockElement]]));

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('not_authenticated');
  });

  test('returns unknown when no indicators are present', async () => {
    const mockFrame = createMockFrame(new Map());

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('unknown');
  });
});

test.describe('ChatGptAdapter - Not Implemented Methods', () => {
  test('submitPrompt throws NotImplemented', async () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const mockFrame = createMockFrame(new Map());

    let thrownError: unknown = null;
    try {
      // eslint-disable-next-line @typescript-eslint/no-unused-vars
      for await (const _event of adapter.submitPrompt(mockFrame, 'test')) {
        // Should not reach here
      }
      // If we get here, the test should fail
      throw new Error('Expected NotImplemented error to be thrown');
    } catch (error) {
      thrownError = error;
    }

    expect(thrownError).not.toBeNull();
    expect(ChatError.isChatError(thrownError)).toBe(true);
    if (ChatError.isChatError(thrownError)) {
      expect(thrownError.code).toBe('NotImplemented');
    }
  });

  test('isStreaming throws NotImplemented', async () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const mockFrame = createMockFrame(new Map());

    await expect(adapter.isStreaming(mockFrame)).rejects.toThrow();
  });

  test('stopGeneration throws NotImplemented', async () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const mockFrame = createMockFrame(new Map());

    await expect(adapter.stopGeneration(mockFrame)).rejects.toThrow();
  });

  // Note: newChat is now implemented and no longer throws NotImplemented
  // See the 'ChatGptAdapter - newChat' test describe block for newChat tests
});

test.describe('ChatGptAdapter - verifyLogin with Mock Server', () => {
  let mockServer: MockServer;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;

  test.beforeAll(async () => {
    // Start mock server on a random port
    mockServer = await startMockServer(0);
    browser = await chromium.launch({ headless: true });
  });

  test.afterAll(async () => {
    await browser?.close();
    await mockServer?.close();
  });

  test.beforeEach(async () => {
    context = await browser.newContext();
    page = await context.newPage();
  });

  test.afterEach(async () => {
    await context?.close();
  });

  test('returns authenticated when logged_in=true on main page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('authenticated');
    if (status.status === 'authenticated') {
      expect(status.username).toBe('TestUser');
    }
  });

  test('returns authenticated with custom username', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&username=JaneDoe`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('authenticated');
    if (status.status === 'authenticated') {
      expect(status.username).toBe('JaneDoe');
    }
  });

  test('returns not_authenticated when logged_in=false on main page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('not_authenticated');
  });

  test('returns authenticated when logged_in=true on settings page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt/settings?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('authenticated');
  });

  test('returns not_authenticated when logged_in=false on settings page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt/settings?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('not_authenticated');
  });

  test('finds profile button element on logged in page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    // Verify the selector actually matches the element
    const profileButton = await page.$('[data-testid="profile-button"]');
    expect(profileButton).not.toBeNull();
  });

  test('finds login button element on logged out page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    // Verify the selector actually matches the element
    const loginButton = await page.$('[data-testid="login-button"]');
    expect(loginButton).not.toBeNull();
  });

  test('finds chat history sidebar when logged in', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const sidebar = await page.$('nav[aria-label="Chat history"]');
    expect(sidebar).not.toBeNull();

    const newChatButton = await page.$('[data-testid="new-chat-button"]');
    expect(newChatButton).not.toBeNull();
  });

  test('chat history sidebar hidden when logged out', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const sidebar = await page.$('nav[aria-label="Chat history"]');
    if (sidebar) {
      const isVisible = await sidebar.isVisible();
      expect(isVisible).toBe(false);
    }
  });

  test('input and submit selectors work on mock page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());

    // Test input selector
    const inputSelector = adapter.inputSelector();
    const input = await page.$(inputSelector.primary);
    expect(input).not.toBeNull();

    // Test submit selector
    const submitSelector = adapter.submitSelector();
    const submit = await page.$(submitSelector.primary);
    expect(submit).not.toBeNull();
  });
});

test.describe('ChatGptAdapter - listChats', () => {
  let mockServer: MockServer;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;

  test.beforeAll(async () => {
    mockServer = await startMockServer(0);
    browser = await chromium.launch({ headless: true });
  });

  test.afterAll(async () => {
    await browser?.close();
    await mockServer?.close();
  });

  test.beforeEach(async () => {
    context = await browser.newContext();
    page = await context.newPage();
  });

  test.afterEach(async () => {
    await context?.close();
  });

  test('returns list of chat summaries', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame());

    expect(chats).toHaveLength(3);
    for (const chat of chats) {
      expect(chat.id).toBeTruthy();
      expect(chat.url).toMatch(/\/c\//);
    }
  });

  test('each chat has valid id extracted from URL', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame());

    expect(chats).toHaveLength(3);

    // Verify each chat has the expected UUID format from our mock
    expect(chats[0].id).toBe('chat-uuid-1');
    expect(chats[1].id).toBe('chat-uuid-2');
    expect(chats[2].id).toBe('chat-uuid-3');
  });

  test('each chat has title from text content', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame());

    expect(chats).toHaveLength(3);

    // Verify each chat has the expected title from our mock
    expect(chats[0].title).toBe('Chat 1 Title');
    expect(chats[1].title).toBe('Chat 2 Title');
    expect(chats[2].title).toBe('Chat 3 Title');
  });

  test('each chat has url matching pattern /c/{id}', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame());

    expect(chats).toHaveLength(3);

    // Verify each chat URL matches the expected pattern
    for (let i = 0; i < chats.length; i++) {
      expect(chats[i].url).toBe(`/c/chat-uuid-${i + 1}`);
    }
  });

  test('limit option works', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=5`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());

    // Request only 2 chats with limit
    const chats = await adapter.listChats(page.mainFrame(), { limit: 2 });

    expect(chats).toHaveLength(2);
    expect(chats[0].id).toBe('chat-uuid-1');
    expect(chats[1].id).toBe('chat-uuid-2');
  });

  test('limit of 0 returns empty array', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame(), { limit: 0 });

    expect(chats).toHaveLength(0);
  });

  test('handles empty chat history (no chats) returns empty array', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=0`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame());

    expect(chats).toHaveLength(0);
  });

  test('returns empty array when logged out (sidebar hidden)', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame());

    // When logged out, the sidebar is not rendered, so no chat items are found
    expect(chats).toHaveLength(0);
  });

  test('limit larger than available chats returns all available', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=2`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());

    // Request more chats than available
    const chats = await adapter.listChats(page.mainFrame(), { limit: 10 });

    // Should return only the 2 available chats
    expect(chats).toHaveLength(2);
  });
});

test.describe('ChatGptAdapter - enumerateMessages', () => {
  let mockServer: MockServer;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;

  test.beforeAll(async () => {
    mockServer = await startMockServer(0);
    browser = await chromium.launch({ headless: true });
  });

  test.afterAll(async () => {
    await browser?.close();
    await mockServer?.close();
  });

  test.beforeEach(async () => {
    context = await browser.newContext();
    page = await context.newPage();
  });

  test.afterEach(async () => {
    await context?.close();
  });

  test('extracts all messages from chat page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/test-chat-1?messages=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    // 3 message pairs = 6 messages total (3 user + 3 assistant)
    expect(messages).toHaveLength(6);
  });

  test('messages have correct roles', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/test-chat-1?messages=2`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    // Check message roles alternate between User and Assistant
    expect(messages[0].role).toBe(MessageRole.User);
    expect(messages[1].role).toBe(MessageRole.Assistant);
    expect(messages[2].role).toBe(MessageRole.User);
    expect(messages[3].role).toBe(MessageRole.Assistant);
  });

  test('messages have non-empty content', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/test-chat-1?messages=2`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    for (const msg of messages) {
      expect(msg.content).toBeTruthy();
      expect(msg.content.length).toBeGreaterThan(0);
    }
  });

  test('messages have correct content', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/test-chat-1?messages=1`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    // Verify specific content from our mock
    expect(messages[0].content).toContain('User message 1');
    expect(messages[1].content).toContain('Assistant response 1');
  });

  test('extracts message IDs when available', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/test-chat-1?messages=1`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    // Our mock generates data-message-id attributes
    expect(messages[0].id).toBe('user-msg-1');
    expect(messages[1].id).toBe('assistant-msg-1');
  });

  test('returns empty array when no messages present', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/empty-chat?messages=0`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    expect(messages).toHaveLength(0);
  });

  test('handles many messages correctly', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/long-chat?messages=10`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    // 10 message pairs = 20 messages total
    expect(messages).toHaveLength(20);

    // Verify first and last messages
    expect(messages[0].role).toBe(MessageRole.User);
    expect(messages[19].role).toBe(MessageRole.Assistant);
  });
});

test.describe('ChatGptAdapter - loadChat', () => {
  let mockServer: MockServer;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;
  let baseUrl: string;

  test.beforeAll(async () => {
    mockServer = await startMockServer(0);
    browser = await chromium.launch({ headless: true });
    baseUrl = `http://localhost:${mockServer.port}`;
  });

  test.afterAll(async () => {
    await browser?.close();
    await mockServer?.close();
  });

  test.beforeEach(async () => {
    context = await browser.newContext({ baseURL: baseUrl });
    page = await context.newPage();
    // Navigate to the base chatgpt page first so relative URLs work
    await page.goto(`${baseUrl}/chatgpt`);
    await page.waitForLoadState('domcontentloaded');
  });

  test.afterEach(async () => {
    await context?.close();
  });

  test('navigates to correct chat URL', async () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    await adapter.loadChat(page.mainFrame(), 'my-test-chat');

    // Verify we navigated to the chat URL
    expect(page.url()).toContain('/c/my-test-chat');
  });

  test('returns ChatSession with correct chat ID', async () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const session = await adapter.loadChat(page.mainFrame(), 'test-chat-123');

    expect(session.id).toBe('test-chat-123');
    expect(session.serviceId).toBe('chatgpt');
  });

  test('returns ChatSession with messages loaded', async () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    // The chat page at /c/{id} will have messages based on query param (default 2 pairs)
    const session = await adapter.loadChat(page.mainFrame(), 'chat-with-messages');

    const messages = session.messages();
    // Default is 2 message pairs = 4 messages
    expect(messages.length).toBeGreaterThanOrEqual(4);
  });

  test('messages in session have correct roles', async () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const session = await adapter.loadChat(page.mainFrame(), 'chat-roles-test');

    const messages = session.messages();
    const roles = messages.map(m => m.role);

    expect(roles).toContain(MessageRole.User);
    expect(roles).toContain(MessageRole.Assistant);
  });

  test('session URL reflects loaded chat', async () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const session = await adapter.loadChat(page.mainFrame(), 'url-test-chat');

    expect(session.url).toContain('/c/url-test-chat');
  });

  test('handles chat with no messages', async () => {
    // Navigate to a chat URL with messages=0 first
    await page.goto(`${baseUrl}/c/empty?messages=0`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    // Navigate to a new empty chat
    const session = await adapter.loadChat(page.mainFrame(), 'new-empty-chat');

    // The loadChat will navigate to /c/new-empty-chat which defaults to 2 message pairs
    // This tests that the session is created even with the default messages
    expect(session.id).toBe('new-empty-chat');
    expect(session.serviceId).toBe('chatgpt');
  });

  test('session messages method returns copy of messages', async () => {
    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const session = await adapter.loadChat(page.mainFrame(), 'copy-test');

    const messages1 = session.messages();
    const messages2 = session.messages();

    // Should return separate arrays (copies)
    expect(messages1).not.toBe(messages2);
    // But with same content
    expect(messages1).toEqual(messages2);
  });
});

test.describe('ChatGptAdapter - newChat', () => {
  let mockServer: MockServer;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;
  let baseUrl: string;

  test.beforeAll(async () => {
    mockServer = await startMockServer(0);
    browser = await chromium.launch({ headless: true });
    baseUrl = `http://localhost:${mockServer.port}`;
  });

  test.afterAll(async () => {
    await browser?.close();
    await mockServer?.close();
  });

  test.beforeEach(async () => {
    context = await browser.newContext({ baseURL: baseUrl });
    page = await context.newPage();
  });

  test.afterEach(async () => {
    await context?.close();
  });

  test('clicks new chat button', async () => {
    // Navigate to a chat page first (which has messages)
    await page.goto(`${baseUrl}/c/existing-chat?messages=2`);
    await page.waitForLoadState('domcontentloaded');

    // Verify we have messages before clicking new chat
    const messagesBefore = await page.$$('[data-message-author-role]');
    expect(messagesBefore.length).toBeGreaterThan(0);

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    await adapter.newChat(page.mainFrame());

    // After newChat, messages should be cleared
    const messagesAfter = await page.$$('[data-message-author-role]');
    expect(messagesAfter.length).toBe(0);
  });

  test('returns ChatSession with no messages', async () => {
    // Navigate to a chat page with messages
    await page.goto(`${baseUrl}/c/existing-chat?messages=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const session = await adapter.newChat(page.mainFrame());

    // The session should have no messages since it's a new chat
    const messages = session.messages();
    expect(messages).toHaveLength(0);
  });

  test('returns ChatSession with correct serviceId', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const session = await adapter.newChat(page.mainFrame());

    expect(session.serviceId).toBe('chatgpt');
  });

  test('returns ChatSession with null title for new chat', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const session = await adapter.newChat(page.mainFrame());

    // New chats don't have a title yet
    expect(session.title).toBeNull();
  });

  test('input field is available after newChat', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    await adapter.newChat(page.mainFrame());

    // Verify input is available
    const input = await page.$('[data-testid="prompt-textarea"]');
    expect(input).not.toBeNull();
  });

  test('input field is empty after newChat', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    // Type something in the input first
    const inputBefore = await page.$('[data-testid="prompt-textarea"]');
    if (inputBefore) {
      await inputBefore.fill('Some text that should be cleared');
    }

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    await adapter.newChat(page.mainFrame());

    // Verify input is empty after newChat
    const inputAfter = await page.$('[data-testid="prompt-textarea"]');
    expect(inputAfter).not.toBeNull();
    if (inputAfter) {
      // eslint-disable-next-line @typescript-eslint/no-explicit-any
      const value = await inputAfter.evaluate((el: any) => el.value);
      expect(value).toBe('');
    }
  });

  test('newChat from a chat page clears messages and resets state', async () => {
    // Start on a chat page with messages
    await page.goto(`${baseUrl}/c/test-chat-id?messages=2`);
    await page.waitForLoadState('domcontentloaded');

    // Verify we're on a chat page with messages
    const messagesBeforeNewChat = await page.$$('[data-message-author-role]');
    expect(messagesBeforeNewChat.length).toBeGreaterThan(0);

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const session = await adapter.newChat(page.mainFrame());

    // Session should have no messages
    expect(session.messages()).toHaveLength(0);

    // DOM should have no messages
    const messagesAfterNewChat = await page.$$('[data-message-author-role]');
    expect(messagesAfterNewChat.length).toBe(0);
  });

  test('newChat generates unique session id', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const session1 = await adapter.newChat(page.mainFrame());

    // Wait a small amount to ensure timestamp differs
    await new Promise(resolve => setTimeout(resolve, 10));

    const session2 = await adapter.newChat(page.mainFrame());

    // Each newChat should generate a unique ID
    expect(session1.id).not.toBe(session2.id);
    expect(session1.id).toMatch(/^new-chat-\d+$/);
    expect(session2.id).toMatch(/^new-chat-\d+$/);
  });

  test('newChat works when starting from main chatgpt page', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter(createMockPlaywrightManager());
    const session = await adapter.newChat(page.mainFrame());

    expect(session).toBeDefined();
    expect(session.id).toBeTruthy();
    expect(session.messages()).toHaveLength(0);
  });
});
