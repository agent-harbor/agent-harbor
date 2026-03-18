/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for GeminiAdapter.
 * Tests login verification, chat management, streaming, quality modes, Gems, and Deep Research
 * against mock Gemini pages.
 */

import { test, expect } from '@playwright/test';
import type { Frame, ElementHandle, Page, Browser, BrowserContext } from 'playwright';
import { chromium } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { GeminiAdapter, type GeminiMode } from '../gemini/index.js';
import { ChatFeature, MessageRole, type ChatStreamEvent } from '../types.js';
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
 * Configuration for Gemini mock page.
 */
interface GeminiConfig {
  loggedIn: boolean;
  username: string;
  chats: number;
  responseDelay: number;
  wordDelay: number;
  streamWords: boolean;
  currentMode: GeminiMode;
  deepResearchEnabled: boolean;
  hasGems: boolean;
  gemCount: number;
}

/**
 * Configuration for Gemini chat page with messages.
 */
interface GeminiChatPageConfig {
  chatId: string;
  messages: number;
  loggedIn: boolean;
  username: string;
  responseDelay: number;
  wordDelay: number;
  streamWords: boolean;
  currentMode: GeminiMode;
  deepResearchEnabled: boolean;
}

/**
 * Parse Gemini config from URL query params.
 */
function parseGeminiConfig(urlString: string): GeminiConfig {
  const url = new URL(urlString, 'http://localhost');
  const params = url.searchParams;
  return {
    loggedIn: params.get('logged_in') !== 'false',
    username: params.get('username') ?? 'TestUser',
    chats: parseInt(params.get('chats') ?? '2', 10),
    responseDelay: parseInt(params.get('response_delay') ?? '100', 10),
    wordDelay: parseInt(params.get('word_delay') ?? '20', 10),
    streamWords: params.get('stream_words') !== 'false',
    currentMode: (params.get('mode') ?? 'quality') as GeminiMode,
    deepResearchEnabled: params.get('deep_research') === 'true',
    hasGems: params.get('gems') === 'true',
    gemCount: parseInt(params.get('gem_count') ?? '3', 10),
  };
}

/**
 * Parse Gemini chat page config from URL path and query params.
 */
function parseGeminiChatPageConfig(urlString: string): GeminiChatPageConfig {
  const url = new URL(urlString, 'http://localhost');
  const params = url.searchParams;
  const pathMatch = url.pathname.match(/\/app\/([^/?#]+)/);
  const chatId = pathMatch ? pathMatch[1] : 'unknown';
  return {
    chatId,
    messages: parseInt(params.get('messages') ?? '2', 10),
    loggedIn: params.get('logged_in') !== 'false',
    username: params.get('username') ?? 'TestUser',
    responseDelay: parseInt(params.get('response_delay') ?? '100', 10),
    wordDelay: parseInt(params.get('word_delay') ?? '20', 10),
    streamWords: params.get('stream_words') !== 'false',
    currentMode: (params.get('mode') ?? 'quality') as GeminiMode,
    deepResearchEnabled: params.get('deep_research') === 'true',
  };
}

/**
 * Generate mock chat items for the sidebar.
 */
function generateChatItems(count: number): string {
  if (count <= 0) {
    return '';
  }

  const items: string[] = [];
  for (let i = 1; i <= count; i++) {
    const uuid = `chat-uuid-${i}`;
    const title = `Chat ${i} Title`;
    items.push(`<a href="/app/${uuid}" data-testid="conversation-item">${title}</a>`);
  }
  return items.join('\n');
}

/**
 * Generate mock chat messages for the chat page.
 */
function generateChatMessages(count: number): string {
  if (count <= 0) {
    return '';
  }

  const messages: string[] = [];
  for (let i = 1; i <= count; i++) {
    // User message
    messages.push(
      `<div class="message" data-message-role="user" data-message-id="user-msg-${i}">User message ${i}: This is a test question.</div>`,
    );
    // Model/assistant message
    messages.push(
      `<div class="message" data-message-role="model" data-message-id="model-msg-${i}">Model response ${i}: This is a test answer.</div>`,
    );
  }
  return messages.join('\n');
}

/**
 * Available quality modes for the mock mode selector.
 */
const MOCK_MODES: { id: GeminiMode; displayName: string }[] = [
  { id: 'fast', displayName: 'Fast' },
  { id: 'quality', displayName: 'Quality' },
  { id: 'creative', displayName: 'Creative' },
];

/**
 * Generate the mode selector dropdown HTML.
 */
function generateModeSelector(currentModeId: GeminiMode): string {
  const currentMode = MOCK_MODES.find(m => m.id === currentModeId) ?? MOCK_MODES[1];

  const modeOptions = MOCK_MODES.map(
    mode =>
      `<div class="mode-option" data-testid="mode-option-${mode.id}" data-mode-id="${mode.id}">${mode.displayName}</div>`,
  ).join('\n');

  return `
    <div class="mode-selector">
      <button
        data-testid="mode-selector"
        data-current-mode="${currentMode.id}"
        aria-label="Select mode"
        aria-expanded="false"
        aria-haspopup="listbox"
      >
        ${currentMode.displayName}
      </button>
      <div class="mode-dropdown" role="listbox" style="display:none">
        ${modeOptions}
      </div>
    </div>
  `;
}

/**
 * Generate JavaScript for the mode selector interaction.
 */
function generateModeSelectorScript(): string {
  return `
      var modeSelectorBtn = document.querySelector('[data-testid="mode-selector"]');
      var modeDropdown = document.querySelector('.mode-dropdown');

      if (modeSelectorBtn && modeDropdown) {
        modeSelectorBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();
          var isExpanded = modeSelectorBtn.getAttribute('aria-expanded') === 'true';
          modeSelectorBtn.setAttribute('aria-expanded', isExpanded ? 'false' : 'true');
          modeDropdown.style.display = isExpanded ? 'none' : 'block';
        });

        var modeOptions = document.querySelectorAll('.mode-option');
        modeOptions.forEach(function(option) {
          option.addEventListener('click', function(e) {
            e.preventDefault();
            e.stopPropagation();
            var modeId = option.getAttribute('data-mode-id');
            var displayName = option.textContent;

            modeSelectorBtn.setAttribute('data-current-mode', modeId);
            modeSelectorBtn.textContent = displayName;

            modeSelectorBtn.setAttribute('aria-expanded', 'false');
            modeDropdown.style.display = 'none';
          });
        });

        document.addEventListener('click', function(e) {
          if (!modeSelectorBtn.contains(e.target) && !modeDropdown.contains(e.target)) {
            modeSelectorBtn.setAttribute('aria-expanded', 'false');
            modeDropdown.style.display = 'none';
          }
        });

        document.addEventListener('keydown', function(e) {
          if (e.key === 'Escape') {
            modeSelectorBtn.setAttribute('aria-expanded', 'false');
            modeDropdown.style.display = 'none';
          }
        });
      }
  `;
}

/**
 * Generate the Deep Research toggle HTML.
 */
function generateDeepResearchToggle(enabled: boolean): string {
  return `
    <button
      aria-label="Deep Research"
      class="deep-research-toggle${enabled ? ' active' : ''}"
      aria-pressed="${enabled}"
    >
      Deep Research
    </button>
  `;
}

/**
 * Generate JavaScript for the Deep Research toggle interaction.
 */
function generateDeepResearchToggleScript(): string {
  return `
      var deepResearchBtn = document.querySelector('.deep-research-toggle');

      if (deepResearchBtn) {
        deepResearchBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();

          var isPressed = deepResearchBtn.getAttribute('aria-pressed') === 'true';
          deepResearchBtn.setAttribute('aria-pressed', isPressed ? 'false' : 'true');

          if (isPressed) {
            deepResearchBtn.classList.remove('active');
          } else {
            deepResearchBtn.classList.add('active');
          }
        });
      }
  `;
}

/**
 * Generate Gems list HTML.
 */
function generateGemsList(count: number): string {
  if (count <= 0) {
    return '';
  }

  const gems: string[] = [];
  for (let i = 1; i <= count; i++) {
    gems.push(`<div data-testid="gem-item" data-gem-id="gem-${i}">Gem ${i}</div>`);
  }

  return `
    <div data-testid="gem-list" style="display:none">
      ${gems.join('\n')}
    </div>
  `;
}

/**
 * Generate JavaScript for Gems panel interaction.
 */
function generateGemsScript(): string {
  return `
      var gemsBtn = document.querySelector('[aria-label="Gems"]');
      var gemsList = document.querySelector('[data-testid="gem-list"]');

      if (gemsBtn && gemsList) {
        gemsBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();
          var isVisible = gemsList.style.display !== 'none';
          gemsList.style.display = isVisible ? 'none' : 'block';
        });

        document.addEventListener('keydown', function(e) {
          if (e.key === 'Escape') {
            gemsList.style.display = 'none';
          }
        });
      }
  `;
}

/**
 * Generate Gemini mock page HTML.
 */
function geminiPageHtml(config: GeminiConfig): string {
  const authSection = config.loggedIn
    ? `<button aria-label="Google Account: ${config.username}">
        <img alt="Google Account" src="" />
        <span>${config.username}</span>
      </button>`
    : `<a href="/ServiceLogin">Sign in</a>`;

  const chatItemsHtml = config.loggedIn ? generateChatItems(config.chats) : '';
  const modeSelectorHtml = config.loggedIn ? generateModeSelector(config.currentMode) : '';
  const deepResearchHtml = config.loggedIn
    ? generateDeepResearchToggle(config.deepResearchEnabled)
    : '';
  const gemsButtonHtml = config.hasGems ? '<button aria-label="Gems">Gems</button>' : '';
  const gemsListHtml = config.hasGems ? generateGemsList(config.gemCount) : '';

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Gemini</title>
<style>
  .mode-selector { position: relative; display: inline-block; }
  .mode-dropdown {
    position: absolute;
    top: 100%;
    left: 0;
    background: white;
    border: 1px solid #ccc;
    border-radius: 4px;
    min-width: 150px;
    z-index: 1000;
  }
  .mode-option {
    padding: 8px 12px;
    cursor: pointer;
  }
  .mode-option:hover {
    background: #f0f0f0;
  }
  .feature-toggles {
    display: inline-block;
    margin-left: 10px;
  }
  .deep-research-toggle {
    padding: 8px 16px;
    border: 1px solid #ccc;
    border-radius: 4px;
    background: white;
    cursor: pointer;
    margin-right: 5px;
  }
  .deep-research-toggle.active {
    background: #e0f7fa;
    border-color: #00bcd4;
  }
  .message {
    margin: 10px 0;
    padding: 10px;
    border-radius: 8px;
  }
  .message[data-message-role="user"] {
    background: #f0f0f0;
  }
  .message[data-message-role="model"] {
    background: #e8f5e9;
  }
  [data-testid="gem-list"] {
    position: absolute;
    background: white;
    border: 1px solid #ccc;
    border-radius: 4px;
    padding: 10px;
    z-index: 1000;
  }
  [data-testid="gem-item"] {
    padding: 8px 12px;
    cursor: pointer;
  }
  [data-testid="gem-item"]:hover {
    background: #f0f0f0;
  }
</style>
</head>
<body>
  <header>
    <div class="logo">Gemini</div>
    ${modeSelectorHtml}
    <div class="feature-toggles">
      ${deepResearchHtml}
      ${gemsButtonHtml}
    </div>
    <div class="auth-buttons">${authSection}</div>
  </header>
  ${gemsListHtml}
  ${
    config.loggedIn
      ? `
  <nav data-testid="conversation-list">
    <button data-testid="new-chat-button">+ New chat</button>
    ${chatItemsHtml}
  </nav>`
      : ''
  }
  <main>
    <div id="messages" data-testid="response-container"></div>
    <div role="textbox" aria-label="Enter a prompt here" contenteditable="true" id="prompt-textarea" data-testid="prompt-textarea"></div>
    <button id="send-button" aria-label="Send message" data-testid="send-button">Send</button>
    <button id="stop-button" aria-label="Stop" data-testid="stop-button" style="display:none">Stop</button>
  </main>
  <script>
    (function() {
      var RESPONSE_DELAY = ${config.responseDelay};
      var WORD_DELAY = ${config.wordDelay};
      var STREAM_WORDS = ${config.streamWords};
      var stopRequested = false;
      var currentStreamInterval = null;

      ${generateModeSelectorScript()}

      ${generateDeepResearchToggleScript()}

      ${generateGemsScript()}

      var newChatBtn = document.querySelector('[data-testid="new-chat-button"]');
      if (newChatBtn) {
        newChatBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var messagesContainer = document.getElementById('messages');
          if (messagesContainer) { messagesContainer.innerHTML = ''; }
          var promptTextarea = document.getElementById('prompt-textarea');
          if (promptTextarea) { promptTextarea.textContent = ''; }
          window.history.pushState({}, '', '/gemini/app');
        });
      }

      // Handle send button click
      var sendBtn = document.getElementById('send-button');
      var stopBtn = document.getElementById('stop-button');
      var messagesContainer = document.getElementById('messages');
      var promptTextarea = document.getElementById('prompt-textarea');

      if (sendBtn && stopBtn && messagesContainer && promptTextarea) {
        sendBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var prompt = promptTextarea.textContent.trim();
          if (!prompt) return;

          stopRequested = false;

          // Add user message
          var userMsgId = 'user-msg-' + Date.now();
          var userMsg = document.createElement('div');
          userMsg.className = 'message';
          userMsg.setAttribute('data-message-role', 'user');
          userMsg.setAttribute('data-message-id', userMsgId);
          userMsg.textContent = prompt;
          messagesContainer.appendChild(userMsg);

          // Clear input
          promptTextarea.textContent = '';

          // Show stop button (streaming started)
          stopBtn.style.display = 'block';

          // Generate response text based on prompt
          var response = 'Mock response to: ' + prompt;
          if (prompt.toLowerCase().includes('2 + 2') || prompt.toLowerCase().includes('2+2')) {
            response = 'The answer is 4.';
          }
          if (prompt.toLowerCase().includes('count from 1 to 5')) {
            response = '1 2 3 4 5';
          }
          if (prompt.toLowerCase().includes('streaming test')) {
            response = 'This is a streaming test with multiple words to verify incremental updates work correctly.';
          }

          // Create model message container
          var modelMsgId = 'model-msg-' + Date.now();
          var modelMsg = document.createElement('div');
          modelMsg.className = 'message';
          modelMsg.setAttribute('data-message-role', 'model');
          modelMsg.setAttribute('data-message-id', modelMsgId);

          if (STREAM_WORDS) {
            var textNode = document.createTextNode('');
            modelMsg.appendChild(textNode);
            messagesContainer.appendChild(modelMsg);

            var words = response.split(/\\s+/);
            var wordIndex = 0;
            var displayedWords = [];

            currentStreamInterval = setInterval(function() {
              if (stopRequested || wordIndex >= words.length) {
                clearInterval(currentStreamInterval);
                currentStreamInterval = null;
                stopBtn.style.display = 'none';
                return;
              }

              displayedWords.push(words[wordIndex]);
              textNode.textContent = displayedWords.join(' ');
              wordIndex++;
            }, WORD_DELAY);
          } else {
            setTimeout(function() {
              modelMsg.textContent = response;
              messagesContainer.appendChild(modelMsg);
              stopBtn.style.display = 'none';
            }, RESPONSE_DELAY);
          }
        });

        stopBtn.addEventListener('click', function(e) {
          e.preventDefault();
          stopRequested = true;
          if (currentStreamInterval) {
            clearInterval(currentStreamInterval);
            currentStreamInterval = null;
          }
          stopBtn.style.display = 'none';
        });
      }
    })();
  </script>
</body>
</html>`;
}

/**
 * Generate Gemini chat page HTML with messages.
 */
function geminiChatPageHtml(config: GeminiChatPageConfig): string {
  const authSection = config.loggedIn
    ? `<button aria-label="Google Account: ${config.username}">
        <img alt="Google Account" src="" />
        <span>${config.username}</span>
      </button>`
    : `<a href="/ServiceLogin">Sign in</a>`;

  const chatTitle = `Chat ${config.chatId}`;
  const messagesHtml = generateChatMessages(config.messages);
  const modeSelectorHtml = config.loggedIn ? generateModeSelector(config.currentMode) : '';
  const deepResearchHtml = config.loggedIn
    ? generateDeepResearchToggle(config.deepResearchEnabled)
    : '';

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>${chatTitle} | Gemini</title>
<style>
  .mode-selector { position: relative; display: inline-block; }
  .mode-dropdown {
    position: absolute;
    top: 100%;
    left: 0;
    background: white;
    border: 1px solid #ccc;
    border-radius: 4px;
    min-width: 150px;
    z-index: 1000;
  }
  .mode-option {
    padding: 8px 12px;
    cursor: pointer;
  }
  .mode-option:hover {
    background: #f0f0f0;
  }
  .feature-toggles {
    display: inline-block;
    margin-left: 10px;
  }
  .deep-research-toggle {
    padding: 8px 16px;
    border: 1px solid #ccc;
    border-radius: 4px;
    background: white;
    cursor: pointer;
    margin-right: 5px;
  }
  .deep-research-toggle.active {
    background: #e0f7fa;
    border-color: #00bcd4;
  }
  .message {
    margin: 10px 0;
    padding: 10px;
    border-radius: 8px;
  }
  .message[data-message-role="user"] {
    background: #f0f0f0;
  }
  .message[data-message-role="model"] {
    background: #e8f5e9;
  }
</style>
</head>
<body>
  <header>
    <div class="logo">Gemini</div>
    ${modeSelectorHtml}
    <div class="feature-toggles">
      ${deepResearchHtml}
    </div>
    <div class="auth-buttons">${authSection}</div>
  </header>
  ${
    config.loggedIn
      ? `
  <nav data-testid="conversation-list">
    <button data-testid="new-chat-button">+ New chat</button>
  </nav>`
      : ''
  }
  <main>
    <h1>${chatTitle}</h1>
    <div id="messages" data-testid="response-container">
      ${messagesHtml}
    </div>
    <div role="textbox" aria-label="Enter a prompt here" contenteditable="true" id="prompt-textarea" data-testid="prompt-textarea"></div>
    <button id="send-button" aria-label="Send message" data-testid="send-button">Send</button>
    <button id="stop-button" aria-label="Stop" data-testid="stop-button" style="display:none">Stop</button>
  </main>
  <script>
    (function() {
      var RESPONSE_DELAY = ${config.responseDelay};
      var WORD_DELAY = ${config.wordDelay};
      var STREAM_WORDS = ${config.streamWords};
      var stopRequested = false;
      var currentStreamInterval = null;

      ${generateModeSelectorScript()}

      ${generateDeepResearchToggleScript()}

      var newChatBtn = document.querySelector('[data-testid="new-chat-button"]');
      if (newChatBtn) {
        newChatBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var messagesContainer = document.getElementById('messages');
          if (messagesContainer) { messagesContainer.innerHTML = ''; }
          var promptTextarea = document.getElementById('prompt-textarea');
          if (promptTextarea) { promptTextarea.textContent = ''; }
          var titleEl = document.querySelector('main h1');
          if (titleEl) { titleEl.textContent = 'New chat'; }
          window.history.pushState({}, '', '/gemini/app');
        });
      }

      // Handle send button click
      var sendBtn = document.getElementById('send-button');
      var stopBtn = document.getElementById('stop-button');
      var messagesContainer = document.getElementById('messages');
      var promptTextarea = document.getElementById('prompt-textarea');

      if (sendBtn && stopBtn && messagesContainer && promptTextarea) {
        sendBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var prompt = promptTextarea.textContent.trim();
          if (!prompt) return;

          stopRequested = false;

          // Add user message
          var userMsgId = 'user-msg-' + Date.now();
          var userMsg = document.createElement('div');
          userMsg.className = 'message';
          userMsg.setAttribute('data-message-role', 'user');
          userMsg.setAttribute('data-message-id', userMsgId);
          userMsg.textContent = prompt;
          messagesContainer.appendChild(userMsg);

          // Clear input
          promptTextarea.textContent = '';

          // Show stop button (streaming started)
          stopBtn.style.display = 'block';

          // Generate response text based on prompt
          var response = 'Mock response to: ' + prompt;
          if (prompt.toLowerCase().includes('2 + 2') || prompt.toLowerCase().includes('2+2')) {
            response = 'The answer is 4.';
          }
          if (prompt.toLowerCase().includes('count from 1 to 5')) {
            response = '1 2 3 4 5';
          }

          // Create model message container
          var modelMsgId = 'model-msg-' + Date.now();
          var modelMsg = document.createElement('div');
          modelMsg.className = 'message';
          modelMsg.setAttribute('data-message-role', 'model');
          modelMsg.setAttribute('data-message-id', modelMsgId);

          if (STREAM_WORDS) {
            var textNode = document.createTextNode('');
            modelMsg.appendChild(textNode);
            messagesContainer.appendChild(modelMsg);

            var words = response.split(/\\s+/);
            var wordIndex = 0;
            var displayedWords = [];

            currentStreamInterval = setInterval(function() {
              if (stopRequested || wordIndex >= words.length) {
                clearInterval(currentStreamInterval);
                currentStreamInterval = null;
                stopBtn.style.display = 'none';
                return;
              }

              displayedWords.push(words[wordIndex]);
              textNode.textContent = displayedWords.join(' ');
              wordIndex++;
            }, WORD_DELAY);
          } else {
            setTimeout(function() {
              modelMsg.textContent = response;
              messagesContainer.appendChild(modelMsg);
              stopBtn.style.display = 'none';
            }, RESPONSE_DELAY);
          }
        });

        stopBtn.addEventListener('click', function(e) {
          e.preventDefault();
          stopRequested = true;
          if (currentStreamInterval) {
            clearInterval(currentStreamInterval);
            currentStreamInterval = null;
          }
          stopBtn.style.display = 'none';
        });
      }
    })();
  </script>
</body>
</html>`;
}

/**
 * Start a minimal mock server for Gemini testing.
 */
function startMockServer(port = 0): Promise<MockServer> {
  const server = http.createServer((req: IncomingMessage, res: ServerResponse) => {
    const url = req.url || '/';

    // Chat page with messages: /app/{chatId}
    if (url.match(/^\/app\/[^/?#]+/)) {
      const config = parseGeminiChatPageConfig(url);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(geminiChatPageHtml(config));
      return;
    }

    // New chat page or main app page
    if (url.startsWith('/gemini/app') || url.startsWith('/app') || url.startsWith('/gemini')) {
      const config = parseGeminiConfig(url);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(geminiPageHtml(config));
      return;
    }

    res.writeHead(404);
    res.end('Not found');
  });

  return new Promise(resolve => {
    server.listen(port, '127.0.0.1', () => {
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

// ============================================================================
// Tests
// ============================================================================

test.describe('GeminiAdapter - Properties', () => {
  test('has correct serviceId', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    expect(adapter.serviceId).toBe('gemini');
  });

  test('has correct displayName', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    expect(adapter.displayName).toBe('Google Gemini');
  });

  test('has correct primaryUrl', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    expect(adapter.primaryUrl).toBe('https://gemini.google.com/app');
  });

  test('supports expected features', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());

    // Features that should be supported
    expect(adapter.supports(ChatFeature.WebSearch)).toBe(true);
    expect(adapter.supports(ChatFeature.CodeExecution)).toBe(true);
    expect(adapter.supports(ChatFeature.ImageGeneration)).toBe(true);
    expect(adapter.supports(ChatFeature.FileUpload)).toBe(true);
    expect(adapter.supports(ChatFeature.VoiceInput)).toBe(true);
    expect(adapter.supports(ChatFeature.ModelSelection)).toBe(true);
    expect(adapter.supports(ChatFeature.ChatHistory)).toBe(true);
    expect(adapter.supports(ChatFeature.ChatSharing)).toBe(true);

    // Features that are tier-dependent (not in base set)
    expect(adapter.supports(ChatFeature.ExtendedThinking)).toBe(false);
    expect(adapter.supports(ChatFeature.DeepResearch)).toBe(false);
    expect(adapter.supports(ChatFeature.Canvas)).toBe(false);
  });

  test('supportedFeatures returns correct set', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const features = adapter.supportedFeatures();

    expect(features.has(ChatFeature.WebSearch)).toBe(true);
    expect(features.has(ChatFeature.CodeExecution)).toBe(true);
    expect(features.has(ChatFeature.ImageGeneration)).toBe(true);
    expect(features.size).toBe(8);
  });

  test('availableModels returns quality modes', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const models = adapter.availableModels();

    expect(models.length).toBe(3);

    // Check Fast mode
    const fast = models.find(m => m.id === 'fast');
    expect(fast).toBeDefined();
    expect(fast!.displayName).toBe('Fast');
    expect(fast!.requiresPaid).toBe(false);

    // Check Quality mode
    const quality = models.find(m => m.id === 'quality');
    expect(quality).toBeDefined();
    expect(quality!.displayName).toBe('Quality');
    expect(quality!.requiresPaid).toBe(false);

    // Check Creative mode
    const creative = models.find(m => m.id === 'creative');
    expect(creative).toBeDefined();
    expect(creative!.displayName).toBe('Creative');
    expect(creative!.requiresPaid).toBe(false);
  });
});

test.describe('GeminiAdapter - Selectors', () => {
  test('inputSelector returns valid selector for contenteditable', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const selector = adapter.inputSelector();

    expect(selector.primary).toBe('div[role="textbox"][aria-label="Enter a prompt here"]');
    expect(selector.fallbacks).toContain('[contenteditable="true"]');
  });

  test('submitSelector returns valid selector', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const selector = adapter.submitSelector();

    expect(selector.primary).toBe('button[aria-label="Send message"]');
    expect(selector.fallbacks.length).toBeGreaterThan(0);
  });

  test('stopSelector returns valid selector', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const selector = adapter.stopSelector();

    expect(selector).not.toBeNull();
    expect(selector!.primary).toBe('button[aria-label="Stop"]');
  });

  test('responseContainerSelector returns valid selector', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const selector = adapter.responseContainerSelector();

    expect(selector.primary).toBe('[data-message-role="model"]');
  });

  test('sidebarSelector returns valid selector', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const selector = adapter.sidebarSelector();

    expect(selector.primary).toBe('[data-testid="conversation-list"]');
  });

  test('newChatSelector returns valid selector', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const selector = adapter.newChatSelector();

    expect(selector.primary).toBe('[data-testid="new-chat-button"]');
    expect(selector.fallbacks).toContain('a[href="/app"]');
  });

  test('chatItemSelector uses /app/ URLs', () => {
    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const selector = adapter.chatItemSelector();

    expect(selector.fallbacks).toContain('a[href^="/app/"]');
  });
});

test.describe('GeminiAdapter - verifyLogin with mock Frame', () => {
  test('returns authenticated when Google Account avatar is present', async () => {
    const mockElement = createMockElement('avatar');
    const mockFrame = createMockFrame(new Map([['img[alt*="Google Account"]', mockElement]]));

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('authenticated');
  });

  test('returns authenticated when Google Account button is present', async () => {
    const mockElement = createMockElement('account-btn', 'TestUser');
    const mockFrame = createMockFrame(
      new Map([['button[aria-label*="Google Account"]', mockElement]]),
    );

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('authenticated');
  });

  test('returns not_authenticated when sign-in link is present', async () => {
    const mockElement = createMockElement('sign-in');
    const mockFrame = createMockFrame(new Map([['a[href*="ServiceLogin"]', mockElement]]));

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('not_authenticated');
  });

  test('returns unknown when no indicators found', async () => {
    const mockFrame = createMockFrame(new Map());

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('unknown');
  });
});

test.describe('GeminiAdapter - Integration with mock server', () => {
  let mockServer: MockServer;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;

  test.beforeAll(async () => {
    mockServer = await startMockServer();
    browser = await launchTestBrowser();
  });

  test.afterAll(async () => {
    await browser.close();
    await mockServer.close();
  });

  test.beforeEach(async () => {
    context = await browser.newContext();
    page = await context.newPage();
  });

  test.afterEach(async () => {
    await context.close();
  });

  test('verifyLogin detects authenticated state from mock server', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/gemini?logged_in=true&username=TestUser`);

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('authenticated');
    if (status.status === 'authenticated') {
      expect(status.username).toBe('TestUser');
    }
  });

  test('verifyLogin detects unauthenticated state from mock server', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/gemini?logged_in=false`);

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('not_authenticated');
  });

  test('listChats returns chat items from sidebar', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/gemini?logged_in=true&chats=3`);

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame(), {});

    expect(chats.length).toBe(3);
    expect(chats[0].id).toBe('chat-uuid-1');
    expect(chats[0].title).toBe('Chat 1 Title');
    expect(chats[0].url).toBe('/app/chat-uuid-1');
  });

  test('listChats respects limit option', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/gemini?logged_in=true&chats=5`);

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame(), { limit: 2 });

    expect(chats.length).toBe(2);
  });

  test('loadChat navigates to chat and loads messages', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/gemini`);

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const session = await adapter.loadChat(page.mainFrame(), 'test-chat?messages=2');

    const messages = session.messages();
    expect(messages.length).toBe(4); // 2 pairs = 4 messages
    expect(messages.some(m => m.role === MessageRole.User)).toBe(true);
    expect(messages.some(m => m.role === MessageRole.Assistant)).toBe(true);
  });

  test('newChat creates a new conversation', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/gemini?logged_in=true`);

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const session = await adapter.newChat(page.mainFrame());

    expect(session.messages()).toHaveLength(0);
    expect(session.id).toContain('new-chat');
  });

  test('enumerateMessages extracts messages from chat page', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/app/test-chat?messages=2`);

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    expect(messages.length).toBe(4);

    const userMessages = messages.filter(m => m.role === MessageRole.User);
    const assistantMessages = messages.filter(m => m.role === MessageRole.Assistant);

    expect(userMessages.length).toBe(2);
    expect(assistantMessages.length).toBe(2);
    expect(userMessages[0].content).toContain('User message 1');
    expect(assistantMessages[0].content).toContain('Model response 1');
  });

  test('submitPrompt yields streaming events', async () => {
    await page.goto(
      `http://127.0.0.1:${mockServer.port}/gemini?logged_in=true&word_delay=10&stream_words=true`,
    );

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const events: ChatStreamEvent[] = [];

    for await (const event of adapter.submitPrompt(page.mainFrame(), 'What is 2 + 2?', {
      timeout: 30000,
    })) {
      events.push(event);
    }

    // Check for expected event types
    const hasStarted = events.some(e => e.event === 'started');
    const hasCompleted = events.some(e => e.event === 'completed');
    const textDeltas = events.filter(e => e.event === 'text_delta');

    expect(hasStarted).toBe(true);
    expect(hasCompleted).toBe(true);
    expect(textDeltas.length).toBeGreaterThan(0);
  });

  test('submitAndWait returns complete response', async () => {
    await page.goto(
      `http://127.0.0.1:${mockServer.port}/gemini?logged_in=true&word_delay=10&stream_words=true`,
    );

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const response = await adapter.submitAndWait(page.mainFrame(), 'What is 2 + 2?', {
      timeout: 30000,
    });

    expect(response.content).toBeTruthy();
    expect(response.content).toContain('4');
  });

  test('quality mode selection works', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/gemini?logged_in=true&mode=quality`);

    const adapter = new GeminiAdapter(createMockPlaywrightManager());

    // Get current mode
    const currentMode = await adapter.getQualityMode(page.mainFrame());
    expect(currentMode).toBe('quality');

    // Select different mode
    await adapter.setQualityMode(page.mainFrame(), 'fast');

    // Verify new mode is selected
    const newMode = await adapter.getQualityMode(page.mainFrame());
    expect(newMode).toBe('fast');
  });

  test('currentModel and selectModel work with quality modes', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/gemini?logged_in=true&mode=quality`);

    const adapter = new GeminiAdapter(createMockPlaywrightManager());

    // Get current model (quality mode)
    const currentModel = await adapter.currentModel(page.mainFrame());
    expect(currentModel).toBe('quality');

    // Select different model (creative mode)
    await adapter.selectModel(page.mainFrame(), 'creative');

    // Verify new model is selected
    const newModel = await adapter.currentModel(page.mainFrame());
    expect(newModel).toBe('creative');
  });

  test('Gems listing works', async () => {
    await page.goto(
      `http://127.0.0.1:${mockServer.port}/gemini?logged_in=true&gems=true&gem_count=3`,
    );

    const adapter = new GeminiAdapter(createMockPlaywrightManager());
    const gems = await adapter.listGems(page.mainFrame());

    expect(gems.length).toBe(3);
    expect(gems[0].id).toBe('gem-1');
    expect(gems[0].name).toBe('Gem 1');
  });
});
