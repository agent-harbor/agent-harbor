/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for GrokAdapter.
 * Tests login verification, Think Mode, DeepSearch, model selection,
 * chat history, and streaming against mock Grok pages.
 */

import { test, expect } from '@playwright/test';
import type { Frame, ElementHandle, Page, Browser, BrowserContext } from 'playwright';
import { chromium } from 'playwright';
import { GrokAdapter } from '../grok/index.js';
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
 * Configuration for Grok mock page.
 */
interface GrokConfig {
  loggedIn: boolean;
  username: string;
  chats: number;
  responseDelay: number;
  /** Delay between words during streaming (ms). Default: 20 */
  wordDelay: number;
  /** Whether to stream word-by-word (true) or add full response at once (false) */
  streamWords: boolean;
  /** Currently selected model ID. Default: 'auto' */
  currentModel: string;
  /** Whether Think Mode is enabled. Default: false */
  thinkModeEnabled: boolean;
  /** Whether DeepSearch is enabled. Default: false */
  deepsearchEnabled: boolean;
}

/**
 * Configuration for Grok chat page with messages.
 */
interface GrokChatPageConfig {
  chatId: string;
  messages: number;
  loggedIn: boolean;
  username: string;
  responseDelay: number;
  wordDelay: number;
  streamWords: boolean;
  currentModel: string;
  thinkModeEnabled: boolean;
  deepsearchEnabled: boolean;
}

/**
 * Parse Grok config from URL query params.
 */
function parseGrokConfig(urlString: string): GrokConfig {
  const url = new URL(urlString, 'http://localhost');
  const params = url.searchParams;
  return {
    loggedIn: params.get('logged_in') !== 'false',
    username: params.get('username') ?? 'TestUser',
    chats: parseInt(params.get('chats') ?? '2', 10),
    responseDelay: parseInt(params.get('response_delay') ?? '100', 10),
    wordDelay: parseInt(params.get('word_delay') ?? '20', 10),
    streamWords: params.get('stream_words') !== 'false',
    currentModel: params.get('model') ?? 'auto',
    thinkModeEnabled: params.get('think_mode') === 'true',
    deepsearchEnabled: params.get('deepsearch') === 'true',
  };
}

/**
 * Parse Grok chat page config from URL path and query params.
 */
function parseGrokChatPageConfig(urlString: string): GrokChatPageConfig {
  const url = new URL(urlString, 'http://localhost');
  const params = url.searchParams;
  // Extract chat ID from URL path: /chat/{chatId}
  const pathMatch = url.pathname.match(/\/chat\/([^/?#]+)/);
  const chatId = pathMatch ? pathMatch[1] : 'unknown';
  return {
    chatId,
    messages: parseInt(params.get('messages') ?? '2', 10),
    loggedIn: params.get('logged_in') !== 'false',
    username: params.get('username') ?? 'TestUser',
    responseDelay: parseInt(params.get('response_delay') ?? '100', 10),
    wordDelay: parseInt(params.get('word_delay') ?? '20', 10),
    streamWords: params.get('stream_words') !== 'false',
    currentModel: params.get('model') ?? 'auto',
    thinkModeEnabled: params.get('think_mode') === 'true',
    deepsearchEnabled: params.get('deepsearch') === 'true',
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
    items.push(`<a href="/chat/${uuid}" data-testid="conversation-item">${title}</a>`);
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
      `<div class="message" data-message-role="user" data-message-id="user-msg-${i}">User message ${i}: This is a test question.</div>`,
    );
    // Assistant message
    messages.push(
      `<div class="message" data-message-role="assistant" data-message-id="assistant-msg-${i}">Assistant response ${i}: This is a test answer.</div>`,
    );
  }
  return messages.join('\n');
}

/**
 * Available models for the mock model selector.
 * These match the models defined in GrokAdapter.availableModels().
 */
const MOCK_MODELS = [
  { id: 'auto', displayName: 'Auto' },
  { id: 'grok-2', displayName: 'Grok 2' },
  { id: 'grok-3', displayName: 'Grok 3' },
  { id: 'grok-4', displayName: 'Grok 4' },
];

/**
 * Generate the model selector dropdown HTML.
 */
function generateModelSelector(currentModelId: string): string {
  const currentModel = MOCK_MODELS.find(m => m.id === currentModelId) ?? MOCK_MODELS[0];

  const modelOptions = MOCK_MODELS.map(
    model =>
      `<div class="model-option" data-testid="model-option-${model.id}" data-model-id="${model.id}">${model.displayName}</div>`,
  ).join('\n');

  return `
    <div class="model-selector">
      <button
        data-testid="model-selector"
        data-current-model="${currentModel.id}"
        aria-label="Model select"
        aria-expanded="false"
        aria-haspopup="listbox"
      >
        ${currentModel.displayName}
      </button>
      <div class="model-dropdown" role="listbox" style="display:none">
        ${modelOptions}
      </div>
    </div>
  `;
}

/**
 * Generate JavaScript for the model selector interaction.
 */
function generateModelSelectorScript(): string {
  return `
      // Model selector functionality
      var modelSelectorBtn = document.querySelector('[data-testid="model-selector"]');
      var modelDropdown = document.querySelector('.model-dropdown');

      if (modelSelectorBtn && modelDropdown) {
        // Toggle dropdown on button click
        modelSelectorBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();
          var isExpanded = modelSelectorBtn.getAttribute('aria-expanded') === 'true';
          modelSelectorBtn.setAttribute('aria-expanded', isExpanded ? 'false' : 'true');
          modelDropdown.style.display = isExpanded ? 'none' : 'block';
        });

        // Handle model option selection
        var modelOptions = document.querySelectorAll('.model-option');
        modelOptions.forEach(function(option) {
          option.addEventListener('click', function(e) {
            e.preventDefault();
            e.stopPropagation();
            var modelId = option.getAttribute('data-model-id');
            var displayName = option.textContent;

            // Update the button to show the selected model
            modelSelectorBtn.setAttribute('data-current-model', modelId);
            modelSelectorBtn.textContent = displayName;

            // Close the dropdown
            modelSelectorBtn.setAttribute('aria-expanded', 'false');
            modelDropdown.style.display = 'none';
          });
        });

        // Close dropdown when clicking outside
        document.addEventListener('click', function(e) {
          if (!modelSelectorBtn.contains(e.target) && !modelDropdown.contains(e.target)) {
            modelSelectorBtn.setAttribute('aria-expanded', 'false');
            modelDropdown.style.display = 'none';
          }
        });

        // Close dropdown on Escape key
        document.addEventListener('keydown', function(e) {
          if (e.key === 'Escape') {
            modelSelectorBtn.setAttribute('aria-expanded', 'false');
            modelDropdown.style.display = 'none';
          }
        });
      }
  `;
}

/**
 * Generate the Think Mode toggle button HTML.
 */
function generateThinkModeToggle(enabled: boolean): string {
  return `
    <button
      class="think-toggle${enabled ? ' active' : ''}"
      aria-pressed="${enabled}"
      aria-label="Think mode"
    >
      Think
    </button>
  `;
}

/**
 * Generate JavaScript for the Think Mode toggle interaction.
 */
function generateThinkModeScript(): string {
  return `
      // Think mode toggle functionality
      var thinkToggleBtn = document.querySelector('.think-toggle');

      if (thinkToggleBtn) {
        thinkToggleBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();

          // Toggle the aria-pressed state
          var isPressed = thinkToggleBtn.getAttribute('aria-pressed') === 'true';
          thinkToggleBtn.setAttribute('aria-pressed', isPressed ? 'false' : 'true');

          // Toggle the active class for visual feedback
          if (isPressed) {
            thinkToggleBtn.classList.remove('active');
          } else {
            thinkToggleBtn.classList.add('active');
          }
        });
      }
  `;
}

/**
 * Generate the DeepSearch toggle button HTML.
 */
function generateDeepsearchToggle(enabled: boolean): string {
  return `
    <button
      class="deepsearch-toggle${enabled ? ' active' : ''}"
      aria-pressed="${enabled}"
      aria-label="DeepSearch"
    >
      DeepSearch
    </button>
  `;
}

/**
 * Generate JavaScript for the DeepSearch toggle interaction.
 */
function generateDeepsearchScript(): string {
  return `
      // DeepSearch toggle functionality
      var deepsearchToggleBtn = document.querySelector('.deepsearch-toggle');

      if (deepsearchToggleBtn) {
        deepsearchToggleBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();

          // Toggle the aria-pressed state
          var isPressed = deepsearchToggleBtn.getAttribute('aria-pressed') === 'true';
          deepsearchToggleBtn.setAttribute('aria-pressed', isPressed ? 'false' : 'true');

          // Toggle the active class for visual feedback
          if (isPressed) {
            deepsearchToggleBtn.classList.remove('active');
          } else {
            deepsearchToggleBtn.classList.add('active');
          }
        });
      }
  `;
}

/**
 * Generate Grok mock page HTML.
 */
function grokPageHtml(config: GrokConfig): string {
  // Auth section: either X profile image (logged in) or sign-in buttons (logged out)
  const authSection = config.loggedIn
    ? `<button data-testid="user-menu" aria-label="Account: @${config.username}">
        <img alt="Profile" src="https://pbs.twimg.com/profile_images/test/avatar.jpg" />
        <span>${config.username}</span>
      </button>`
    : `<a href="/sign-in" data-testid="sign-in-button">Sign in</a>
       <a href="/sign-up">Sign up</a>`;

  const chatItemsHtml = config.loggedIn ? generateChatItems(config.chats) : '';
  const modelSelectorHtml = config.loggedIn ? generateModelSelector(config.currentModel) : '';
  const thinkModeToggleHtml = config.loggedIn
    ? generateThinkModeToggle(config.thinkModeEnabled)
    : '';
  const deepsearchToggleHtml = config.loggedIn
    ? generateDeepsearchToggle(config.deepsearchEnabled)
    : '';

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Grok</title>
<style>
  .model-selector { position: relative; display: inline-block; }
  .model-dropdown {
    position: absolute;
    top: 100%;
    left: 0;
    background: white;
    border: 1px solid #ccc;
    border-radius: 4px;
    min-width: 150px;
    z-index: 1000;
  }
  .model-option {
    padding: 8px 12px;
    cursor: pointer;
  }
  .model-option:hover {
    background: #f0f0f0;
  }
  .feature-toggles {
    display: inline-block;
    margin-left: 10px;
  }
  .think-toggle, .deepsearch-toggle {
    padding: 8px 16px;
    border: 1px solid #ccc;
    border-radius: 4px;
    background: white;
    cursor: pointer;
    margin-right: 5px;
  }
  .think-toggle.active, .deepsearch-toggle.active {
    background: #e0f7fa;
    border-color: #00bcd4;
  }
</style>
</head>
<body>
  <header>
    <div class="logo">Grok</div>
    ${modelSelectorHtml}
    <div class="feature-toggles">
      ${thinkModeToggleHtml}
      ${deepsearchToggleHtml}
    </div>
    <div class="auth-buttons">${authSection}</div>
  </header>
  ${
    config.loggedIn
      ? `
  <nav aria-label="Chat history" data-testid="conversation-list">
    <a href="/" data-testid="new-chat-button">+ New chat</a>
    ${chatItemsHtml}
  </nav>`
      : ''
  }
  <main>
    <div id="messages" data-testid="response-container"></div>
    <div
      id="prompt-textarea"
      data-testid="prompt-textarea"
      role="textbox"
      aria-label="Ask Grok anything"
      contenteditable="true"
    ></div>
    <button id="send-button" data-testid="send-button" aria-label="Submit">Submit</button>
    <button id="stop-button" data-testid="stop-button" aria-label="Stop" style="display:none">Stop</button>
  </main>
  <script>
    (function() {
      var RESPONSE_DELAY = ${config.responseDelay};
      var WORD_DELAY = ${config.wordDelay};
      var STREAM_WORDS = ${config.streamWords};
      var stopRequested = false;
      var currentStreamInterval = null;

      ${generateModelSelectorScript()}

      ${generateThinkModeScript()}

      ${generateDeepsearchScript()}

      var newChatBtn = document.querySelector('[data-testid="new-chat-button"]');
      if (newChatBtn) {
        newChatBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var messagesContainer = document.getElementById('messages');
          if (messagesContainer) { messagesContainer.innerHTML = ''; }
          var promptTextarea = document.getElementById('prompt-textarea');
          if (promptTextarea) { promptTextarea.textContent = ''; }
          window.history.pushState({}, '', '/');
        });
      }

      // Handle send button click - simulate streaming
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
          var response = 'Mock Grok response to: ' + prompt;
          if (prompt.toLowerCase().includes('2 + 2') || prompt.toLowerCase().includes('2+2')) {
            response = 'The answer is 4.';
          }
          if (prompt.toLowerCase().includes('count from 1 to 5')) {
            response = '1 2 3 4 5';
          }
          if (prompt.toLowerCase().includes('streaming test')) {
            response = 'This is a streaming test with multiple words to verify incremental updates work correctly.';
          }

          // Create assistant message container
          var assistantMsgId = 'assistant-msg-' + Date.now();
          var assistantMsg = document.createElement('div');
          assistantMsg.className = 'message';
          assistantMsg.setAttribute('data-message-role', 'assistant');
          assistantMsg.setAttribute('data-message-id', assistantMsgId);

          if (STREAM_WORDS) {
            // Stream word-by-word for testing MutationObserver
            var textNode = document.createTextNode('');
            assistantMsg.appendChild(textNode);
            messagesContainer.appendChild(assistantMsg);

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

              // Add next word using DOM manipulation that triggers MutationObserver
              displayedWords.push(words[wordIndex]);
              textNode.textContent = displayedWords.join(' ');
              wordIndex++;
            }, WORD_DELAY);
          } else {
            // Add full response at once after delay (legacy behavior)
            setTimeout(function() {
              assistantMsg.textContent = response;
              messagesContainer.appendChild(assistantMsg);
              stopBtn.style.display = 'none';
            }, RESPONSE_DELAY);
          }
        });

        // Handle stop button click
        stopBtn.addEventListener('click', function(e) {
          e.preventDefault();
          stopRequested = true;
          if (currentStreamInterval) {
            clearInterval(currentStreamInterval);
            currentStreamInterval = null;
          }
          // Hide stop button immediately (generation stopped)
          stopBtn.style.display = 'none';
        });
      }
    })();
  </script>
</body>
</html>`;
}

/**
 * Generate Grok chat page HTML with messages.
 */
function grokChatPageHtml(config: GrokChatPageConfig): string {
  const authSection = config.loggedIn
    ? `<button data-testid="user-menu" aria-label="Account: @${config.username}">
        <img alt="Profile" src="https://pbs.twimg.com/profile_images/test/avatar.jpg" />
        <span>${config.username}</span>
      </button>`
    : `<a href="/sign-in" data-testid="sign-in-button">Sign in</a>
       <a href="/sign-up">Sign up</a>`;

  const chatTitle = `Chat ${config.chatId}`;
  const messagesHtml = generateChatMessages(config.messages);
  const modelSelectorHtml = config.loggedIn ? generateModelSelector(config.currentModel) : '';
  const thinkModeToggleHtml = config.loggedIn
    ? generateThinkModeToggle(config.thinkModeEnabled)
    : '';
  const deepsearchToggleHtml = config.loggedIn
    ? generateDeepsearchToggle(config.deepsearchEnabled)
    : '';

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>${chatTitle} | Grok</title>
<style>
  .model-selector { position: relative; display: inline-block; }
  .model-dropdown {
    position: absolute;
    top: 100%;
    left: 0;
    background: white;
    border: 1px solid #ccc;
    border-radius: 4px;
    min-width: 150px;
    z-index: 1000;
  }
  .model-option {
    padding: 8px 12px;
    cursor: pointer;
  }
  .model-option:hover {
    background: #f0f0f0;
  }
  .feature-toggles {
    display: inline-block;
    margin-left: 10px;
  }
  .think-toggle, .deepsearch-toggle {
    padding: 8px 16px;
    border: 1px solid #ccc;
    border-radius: 4px;
    background: white;
    cursor: pointer;
    margin-right: 5px;
  }
  .think-toggle.active, .deepsearch-toggle.active {
    background: #e0f7fa;
    border-color: #00bcd4;
  }
</style>
</head>
<body>
  <header>
    <div class="logo">Grok</div>
    ${modelSelectorHtml}
    <div class="feature-toggles">
      ${thinkModeToggleHtml}
      ${deepsearchToggleHtml}
    </div>
    <div class="auth-buttons">${authSection}</div>
  </header>
  ${
    config.loggedIn
      ? `
  <nav aria-label="Chat history" data-testid="conversation-list">
    <a href="/" data-testid="new-chat-button">+ New chat</a>
  </nav>`
      : ''
  }
  <main>
    <h1>${chatTitle}</h1>
    <div id="messages" data-testid="response-container">
      ${messagesHtml}
    </div>
    <div
      id="prompt-textarea"
      data-testid="prompt-textarea"
      role="textbox"
      aria-label="Ask Grok anything"
      contenteditable="true"
    ></div>
    <button id="send-button" data-testid="send-button" aria-label="Submit">Submit</button>
    <button id="stop-button" data-testid="stop-button" aria-label="Stop" style="display:none">Stop</button>
  </main>
  <script>
    (function() {
      var RESPONSE_DELAY = ${config.responseDelay};
      var WORD_DELAY = ${config.wordDelay};
      var STREAM_WORDS = ${config.streamWords};
      var stopRequested = false;
      var currentStreamInterval = null;

      ${generateModelSelectorScript()}

      ${generateThinkModeScript()}

      ${generateDeepsearchScript()}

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
          window.history.pushState({}, '', '/');
        });
      }

      // Handle send button click - simulate streaming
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
          var response = 'Mock Grok response to: ' + prompt;
          if (prompt.toLowerCase().includes('2 + 2') || prompt.toLowerCase().includes('2+2')) {
            response = 'The answer is 4.';
          }
          if (prompt.toLowerCase().includes('count from 1 to 5')) {
            response = '1 2 3 4 5';
          }
          if (prompt.toLowerCase().includes('streaming test')) {
            response = 'This is a streaming test with multiple words to verify incremental updates work correctly.';
          }

          // Create assistant message container
          var assistantMsgId = 'assistant-msg-' + Date.now();
          var assistantMsg = document.createElement('div');
          assistantMsg.className = 'message';
          assistantMsg.setAttribute('data-message-role', 'assistant');
          assistantMsg.setAttribute('data-message-id', assistantMsgId);

          if (STREAM_WORDS) {
            // Stream word-by-word for testing MutationObserver
            var textNode = document.createTextNode('');
            assistantMsg.appendChild(textNode);
            messagesContainer.appendChild(assistantMsg);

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

              // Add next word using DOM manipulation that triggers MutationObserver
              displayedWords.push(words[wordIndex]);
              textNode.textContent = displayedWords.join(' ');
              wordIndex++;
            }, WORD_DELAY);
          } else {
            // Add full response at once after delay (legacy behavior)
            setTimeout(function() {
              assistantMsg.textContent = response;
              messagesContainer.appendChild(assistantMsg);
              stopBtn.style.display = 'none';
            }, RESPONSE_DELAY);
          }
        });

        // Handle stop button click
        stopBtn.addEventListener('click', function(e) {
          e.preventDefault();
          stopRequested = true;
          if (currentStreamInterval) {
            clearInterval(currentStreamInterval);
            currentStreamInterval = null;
          }
          // Hide stop button immediately (generation stopped)
          stopBtn.style.display = 'none';
        });
      }
    })();
  </script>
</body>
</html>`;
}

/**
 * Generate Grok Imagine page HTML.
 */
function grokImaginePageHtml(loggedIn: boolean, username: string = 'TestUser'): string {
  const authSection = loggedIn
    ? `<button data-testid="user-menu" aria-label="Account: @${username}">
        <img alt="Profile" src="https://pbs.twimg.com/profile_images/test/avatar.jpg" />
        <span>${username}</span>
      </button>`
    : `<a href="/sign-in" data-testid="sign-in-button">Sign in</a>`;

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Grok Imagine</title>
<style>
  .imagine-container { max-width: 800px; margin: 0 auto; padding: 20px; }
  .image-result { margin: 10px; padding: 10px; border: 1px solid #ccc; }
  .image-result img { max-width: 100%; }
</style>
</head>
<body>
  <header>
    <div class="logo">Grok</div>
    <a href="/" data-testid="new-chat-button">Back to Chat</a>
    <div class="auth-buttons">${authSection}</div>
  </header>
  <div class="imagine-container">
    <h1>Grok Imagine</h1>
    <input type="text" data-testid="imagine-prompt" placeholder="Describe an image..." />
    <button data-testid="generate-image-button">Generate</button>
    <div id="results" data-testid="image-results"></div>
  </div>
  <script>
    (function() {
      var generateBtn = document.querySelector('[data-testid="generate-image-button"]');
      var promptInput = document.querySelector('[data-testid="imagine-prompt"]');
      var resultsContainer = document.getElementById('results');

      if (generateBtn && promptInput && resultsContainer) {
        generateBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var prompt = promptInput.value.trim();
          if (!prompt) return;

          // Simulate image generation delay
          setTimeout(function() {
            var result = document.createElement('div');
            result.className = 'image-result';
            result.setAttribute('data-testid', 'image-result');
            result.innerHTML = '<img src="https://example.com/generated-image.jpg" alt="Generated image" />';
            resultsContainer.appendChild(result);
          }, 500);
        });
      }
    })();
  </script>
</body>
</html>`;
}

/**
 * Start a minimal mock server for Grok testing.
 */
function startMockServer(port = 0): Promise<MockServer> {
  const server = http.createServer((req: IncomingMessage, res: ServerResponse) => {
    const url = req.url || '/';

    // Imagine page
    if (url.startsWith('/imagine')) {
      const params = new URL(url, 'http://localhost').searchParams;
      const loggedIn = params.get('logged_in') !== 'false';
      const username = params.get('username') ?? 'TestUser';
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(grokImaginePageHtml(loggedIn, username));
      return;
    }

    // Chat page with messages: /chat/{chatId}
    if (url.match(/^\/chat\/[^/?#]+/)) {
      const config = parseGrokChatPageConfig(url);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(grokChatPageHtml(config));
      return;
    }

    // Main Grok page (also handles / and /grok)
    if (url === '/' || url.startsWith('/?') || url.startsWith('/grok')) {
      const config = parseGrokConfig(url);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(grokPageHtml(config));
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

test.describe('GrokAdapter - Properties', () => {
  test('has correct serviceId', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    expect(adapter.serviceId).toBe('grok');
  });

  test('has correct displayName', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    expect(adapter.displayName).toBe('Grok');
  });

  test('has correct primaryUrl', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    expect(adapter.primaryUrl).toBe('https://grok.com');
  });

  test('supports expected features', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Features that should be supported (free tier)
    expect(adapter.supports(ChatFeature.ExtendedThinking)).toBe(true); // Think Mode
    expect(adapter.supports(ChatFeature.DeepResearch)).toBe(true); // DeepSearch
    expect(adapter.supports(ChatFeature.WebSearch)).toBe(true);
    expect(adapter.supports(ChatFeature.FileUpload)).toBe(true);
    expect(adapter.supports(ChatFeature.VoiceInput)).toBe(true);
    expect(adapter.supports(ChatFeature.ModelSelection)).toBe(true);
    expect(adapter.supports(ChatFeature.ChatHistory)).toBe(true);

    // Features that should NOT be supported on free tier
    expect(adapter.supports(ChatFeature.ImageGeneration)).toBe(false); // Premium
    expect(adapter.supports(ChatFeature.VideoGeneration)).toBe(false); // Premium
    expect(adapter.supports(ChatFeature.CodeExecution)).toBe(false); // Grok Studio
    expect(adapter.supports(ChatFeature.Artifacts)).toBe(false);
    expect(adapter.supports(ChatFeature.Canvas)).toBe(false);
  });

  test('supportedFeatures returns correct set', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const features = adapter.supportedFeatures();

    expect(features.has(ChatFeature.ExtendedThinking)).toBe(true);
    expect(features.has(ChatFeature.DeepResearch)).toBe(true);
    expect(features.has(ChatFeature.WebSearch)).toBe(true);
    expect(features.has(ChatFeature.ModelSelection)).toBe(true);
    expect(features.size).toBe(7);
  });

  test('availableModels returns expected models', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const models = adapter.availableModels();

    expect(models.length).toBe(4);

    // Check Auto (free)
    const autoModel = models.find(m => m.id === 'auto');
    expect(autoModel).toBeDefined();
    expect(autoModel!.displayName).toBe('Auto');
    expect(autoModel!.requiresPaid).toBe(false);

    // Check Grok 2 (free)
    const grok2 = models.find(m => m.id === 'grok-2');
    expect(grok2).toBeDefined();
    expect(grok2!.displayName).toBe('Grok 2');
    expect(grok2!.requiresPaid).toBe(false);

    // Check Grok 3 (free)
    const grok3 = models.find(m => m.id === 'grok-3');
    expect(grok3).toBeDefined();
    expect(grok3!.displayName).toBe('Grok 3');
    expect(grok3!.requiresPaid).toBe(false);

    // Check Grok 4 (paid, with ExtendedThinking)
    const grok4 = models.find(m => m.id === 'grok-4');
    expect(grok4).toBeDefined();
    expect(grok4!.displayName).toBe('Grok 4');
    expect(grok4!.requiresPaid).toBe(true);
    expect(grok4!.modelFeatures.has(ChatFeature.ExtendedThinking)).toBe(true);
  });
});

test.describe('GrokAdapter - Selectors', () => {
  test('inputSelector returns valid selector', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const selector = adapter.inputSelector();

    expect(selector.primary).toBe('div[role="textbox"][aria-label="Ask Grok anything"]');
    expect(selector.fallbacks.length).toBeGreaterThan(0);
  });

  test('submitSelector returns valid selector', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const selector = adapter.submitSelector();

    expect(selector.primary).toBe('button[aria-label="Submit"]');
    expect(selector.fallbacks.length).toBeGreaterThan(0);
  });

  test('stopSelector returns valid selector', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const selector = adapter.stopSelector();

    expect(selector).not.toBeNull();
    expect(selector!.primary).toBe('button[aria-label="Stop"]');
  });

  test('responseContainerSelector returns valid selector', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const selector = adapter.responseContainerSelector();

    expect(selector.primary).toBe('[data-message-role="assistant"]');
  });

  test('sidebarSelector returns valid selector', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const selector = adapter.sidebarSelector();

    expect(selector.primary).toBe('[data-testid="conversation-list"]');
  });

  test('newChatSelector returns valid selector', () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const selector = adapter.newChatSelector();

    expect(selector.primary).toBe('[data-testid="new-chat-button"]');
  });
});

test.describe('GrokAdapter - verifyLogin with mock Frame', () => {
  test('returns authenticated when X profile image is present', async () => {
    const mockElement = createMockElement('profile-img');
    const mockFrame = createMockFrame(new Map([['img[src*="pbs.twimg.com"]', mockElement]]));

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('authenticated');
  });

  test('returns authenticated when user menu is present', async () => {
    const mockElement = createMockElement('user-menu', 'TestUser');
    const mockFrame = createMockFrame(new Map([['[data-testid="user-menu"]', mockElement]]));

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('authenticated');
  });

  test('returns not_authenticated when sign-in link is present', async () => {
    const mockElement = createMockElement('sign-in-link');
    const mockFrame = createMockFrame(new Map([['a[href="/sign-in"]', mockElement]]));

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('not_authenticated');
  });

  test('returns not_authenticated when sign-in button is present', async () => {
    const mockElement = createMockElement('sign-in-btn');
    const mockFrame = createMockFrame(new Map([['[data-testid="sign-in-button"]', mockElement]]));

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('not_authenticated');
  });

  test('returns unknown when no indicators are present', async () => {
    const mockFrame = createMockFrame(new Map());

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('unknown');
  });
});

test.describe('GrokAdapter - Implemented Methods with Mock Frame', () => {
  test('isStreaming returns false when stop button not found', async () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const mockFrame = createMockFrame(new Map());

    const streaming = await adapter.isStreaming(mockFrame);
    expect(streaming).toBe(false);
  });

  test('stopGeneration does nothing when stop button not found', async () => {
    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const mockFrame = createMockFrame(new Map());

    // Should not throw
    await expect(adapter.stopGeneration(mockFrame)).resolves.not.toThrow();
  });
});

test.describe('GrokAdapter - verifyLogin with Mock Server', () => {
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

  test('returns authenticated when logged_in=true on main page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('authenticated');
    if (status.status === 'authenticated') {
      expect(status.username).toBe('TestUser');
    }
  });

  test('returns authenticated with custom username', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&username=JaneDoe`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('authenticated');
    if (status.status === 'authenticated') {
      expect(status.username).toBe('JaneDoe');
    }
  });

  test('returns not_authenticated when logged_in=false on main page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('not_authenticated');
  });

  test('finds X profile image when logged in', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const profileImg = await page.$('img[src*="pbs.twimg.com"]');
    expect(profileImg).not.toBeNull();
  });

  test('finds sign-in button when logged out', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const signInBtn = await page.$('[data-testid="sign-in-button"]');
    expect(signInBtn).not.toBeNull();
  });

  test('finds chat history sidebar when logged in', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const sidebar = await page.$('[data-testid="conversation-list"]');
    expect(sidebar).not.toBeNull();

    const newChatButton = await page.$('[data-testid="new-chat-button"]');
    expect(newChatButton).not.toBeNull();
  });

  test('input and submit selectors work on mock page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Test input selector (uses fallback since mock uses data-testid)
    const input = await page.$('[data-testid="prompt-textarea"]');
    expect(input).not.toBeNull();

    // Test submit selector
    const submitSelector = adapter.submitSelector();
    const submit = await page.$(submitSelector.primary);
    expect(submit).not.toBeNull();
  });
});

test.describe('GrokAdapter - listChats', () => {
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
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame());

    expect(chats).toHaveLength(3);
    for (const chat of chats) {
      expect(chat.id).toBeTruthy();
      expect(chat.url).toMatch(/\/chat\//);
    }
  });

  test('each chat has valid id extracted from URL', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame());

    expect(chats).toHaveLength(3);

    // Verify each chat has the expected UUID format from our mock
    expect(chats[0].id).toBe('chat-uuid-1');
    expect(chats[1].id).toBe('chat-uuid-2');
    expect(chats[2].id).toBe('chat-uuid-3');
  });

  test('each chat has title from text content', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame());

    expect(chats).toHaveLength(3);

    // Verify each chat has the expected title from our mock
    expect(chats[0].title).toBe('Chat 1 Title');
    expect(chats[1].title).toBe('Chat 2 Title');
    expect(chats[2].title).toBe('Chat 3 Title');
  });

  test('limit option works', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&chats=5`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Request only 2 chats with limit
    const chats = await adapter.listChats(page.mainFrame(), { limit: 2 });

    expect(chats).toHaveLength(2);
    expect(chats[0].id).toBe('chat-uuid-1');
    expect(chats[1].id).toBe('chat-uuid-2');
  });

  test('limit of 0 returns empty array', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame(), { limit: 0 });

    expect(chats).toHaveLength(0);
  });

  test('handles empty chat history returns empty array', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&chats=0`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame());

    expect(chats).toHaveLength(0);
  });
});

test.describe('GrokAdapter - enumerateMessages', () => {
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
    await page.goto(`http://localhost:${mockServer.port}/chat/test-chat-1?messages=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    // 3 message pairs = 6 messages total (3 user + 3 assistant)
    expect(messages).toHaveLength(6);
  });

  test('messages have correct roles', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chat/test-chat-1?messages=2`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    // Check message roles alternate between User and Assistant
    expect(messages[0].role).toBe(MessageRole.User);
    expect(messages[1].role).toBe(MessageRole.Assistant);
    expect(messages[2].role).toBe(MessageRole.User);
    expect(messages[3].role).toBe(MessageRole.Assistant);
  });

  test('messages have non-empty content', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chat/test-chat-1?messages=2`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    for (const msg of messages) {
      expect(msg.content).toBeTruthy();
      expect(msg.content.length).toBeGreaterThan(0);
    }
  });

  test('messages have correct content', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chat/test-chat-1?messages=1`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    expect(messages).toHaveLength(2);
    expect(messages[0].content).toContain('User message 1');
    expect(messages[1].content).toContain('Assistant response 1');
  });

  test('messages have ids', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chat/test-chat-1?messages=2`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    for (const msg of messages) {
      expect(msg.id).toBeTruthy();
    }
  });

  test('returns empty array for empty chat', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chat/test-chat-1?messages=0`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    expect(messages).toHaveLength(0);
  });
});

test.describe('GrokAdapter - Model Selection', () => {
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

  test('currentModel returns auto by default', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const model = await adapter.currentModel(page.mainFrame());

    expect(model).toBe('auto');
  });

  test('currentModel returns configured model', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&model=grok-3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const model = await adapter.currentModel(page.mainFrame());

    expect(model).toBe('grok-3');
  });

  test('selectModel changes current model', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&model=auto`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Initial model should be auto
    expect(await adapter.currentModel(page.mainFrame())).toBe('auto');

    // Select Grok 3
    await adapter.selectModel(page.mainFrame(), 'grok-3');

    // Model should now be Grok 3
    expect(await adapter.currentModel(page.mainFrame())).toBe('grok-3');
  });

  test('selectModel throws for invalid model', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    await expect(adapter.selectModel(page.mainFrame(), 'invalid-model')).rejects.toThrow(
      /Invalid model ID/,
    );
  });
});

test.describe('GrokAdapter - Think Mode', () => {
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

  test('isThinkModeEnabled returns false by default', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const enabled = await adapter.isThinkModeEnabled(page.mainFrame());

    expect(enabled).toBe(false);
  });

  test('isThinkModeEnabled returns true when enabled', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&think_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const enabled = await adapter.isThinkModeEnabled(page.mainFrame());

    expect(enabled).toBe(true);
  });

  test('setThinkMode enables Think Mode', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Initial state should be disabled
    expect(await adapter.isThinkModeEnabled(page.mainFrame())).toBe(false);

    // Enable Think Mode
    await adapter.setThinkMode(page.mainFrame(), true);

    // Should now be enabled
    expect(await adapter.isThinkModeEnabled(page.mainFrame())).toBe(true);
  });

  test('setThinkMode disables Think Mode', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&think_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Initial state should be enabled
    expect(await adapter.isThinkModeEnabled(page.mainFrame())).toBe(true);

    // Disable Think Mode
    await adapter.setThinkMode(page.mainFrame(), false);

    // Should now be disabled
    expect(await adapter.isThinkModeEnabled(page.mainFrame())).toBe(false);
  });

  test('setExtendedThinking is alias for setThinkMode', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Enable via setExtendedThinking
    await adapter.setExtendedThinking(page.mainFrame(), true);

    // Should be enabled (checked via isThinkModeEnabled)
    expect(await adapter.isThinkModeEnabled(page.mainFrame())).toBe(true);
  });
});

test.describe('GrokAdapter - DeepSearch', () => {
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

  test('isDeepsearchEnabled returns false by default', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const enabled = await adapter.isDeepsearchEnabled(page.mainFrame());

    expect(enabled).toBe(false);
  });

  test('isDeepsearchEnabled returns true when enabled', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&deepsearch=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const enabled = await adapter.isDeepsearchEnabled(page.mainFrame());

    expect(enabled).toBe(true);
  });

  test('setDeepsearch enables DeepSearch', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Initial state should be disabled
    expect(await adapter.isDeepsearchEnabled(page.mainFrame())).toBe(false);

    // Enable DeepSearch
    await adapter.setDeepsearch(page.mainFrame(), true);

    // Should now be enabled
    expect(await adapter.isDeepsearchEnabled(page.mainFrame())).toBe(true);
  });

  test('setDeepsearch disables DeepSearch', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&deepsearch=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Initial state should be enabled
    expect(await adapter.isDeepsearchEnabled(page.mainFrame())).toBe(true);

    // Disable DeepSearch
    await adapter.setDeepsearch(page.mainFrame(), false);

    // Should now be disabled
    expect(await adapter.isDeepsearchEnabled(page.mainFrame())).toBe(false);
  });

  test('setWebSearch is alias for setDeepsearch', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Enable via setWebSearch
    await adapter.setWebSearch(page.mainFrame(), true);

    // Should be enabled (checked via isDeepsearchEnabled)
    expect(await adapter.isDeepsearchEnabled(page.mainFrame())).toBe(true);
  });
});

test.describe('GrokAdapter - Streaming', () => {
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

  test('submitPrompt returns started and completed events', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&word_delay=10`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const events: ChatStreamEvent[] = [];

    for await (const event of adapter.submitPrompt(page.mainFrame(), 'Hello')) {
      events.push(event);
    }

    // Should have started and completed events
    expect(events.some(e => e.event === 'started')).toBe(true);
    expect(events.some(e => e.event === 'completed')).toBe(true);
  });

  test('submitPrompt yields text_delta events during streaming', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&word_delay=10`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const events: ChatStreamEvent[] = [];

    for await (const event of adapter.submitPrompt(page.mainFrame(), 'streaming test')) {
      events.push(event);
    }

    // Should have text_delta events
    const textDeltas = events.filter(e => e.event === 'text_delta');
    expect(textDeltas.length).toBeGreaterThan(0);
  });

  test('submitAndWait returns complete response', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&word_delay=10`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const response = await adapter.submitAndWait(page.mainFrame(), '2 + 2');

    expect(response.content).toContain('4');
  });

  test('isStreaming returns true during streaming', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&word_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Start streaming
    const streamGenerator = adapter.submitPrompt(page.mainFrame(), 'streaming test');

    // Get first event to ensure streaming has started
    const firstResult = await streamGenerator.next();
    expect(firstResult.done).toBe(false);

    // Should be streaming
    const streaming = await adapter.isStreaming(page.mainFrame());
    expect(streaming).toBe(true);

    // Consume remaining events
    for await (const _ of streamGenerator) {
      // Just consume
    }
  });

  test('stopGeneration stops streaming', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true&word_delay=100`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Start streaming
    const streamGenerator = adapter.submitPrompt(page.mainFrame(), 'streaming test');

    // Get first event
    await streamGenerator.next();

    // Wait a bit for streaming to be in progress
    await page.waitForTimeout(50);

    // Stop generation
    await adapter.stopGeneration(page.mainFrame());

    // Wait a bit for stop to take effect
    await page.waitForTimeout(50);

    // Should no longer be streaming
    const streaming = await adapter.isStreaming(page.mainFrame());
    expect(streaming).toBe(false);
  });
});

test.describe('GrokAdapter - loadChat and newChat', () => {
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

  test('loadChat navigates to chat and returns session', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const session = await adapter.loadChat(page.mainFrame(), 'test-chat-123');

    expect(session.id).toBe('test-chat-123');
    expect(session.serviceId).toBe('grok');
    expect(session.url).toContain('/chat/test-chat-123');
  });

  test('loadChat loads messages from existing chat', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());

    // Navigate to a chat with messages (add messages param to URL)
    await page.goto(`http://localhost:${mockServer.port}/chat/test-chat-1?messages=2`);
    await page.waitForLoadState('domcontentloaded');

    const messages = await adapter.enumerateMessages(page.mainFrame());

    expect(messages.length).toBe(4); // 2 pairs
  });

  test('newChat creates empty session', async () => {
    await page.goto(`http://localhost:${mockServer.port}/?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new GrokAdapter(createMockPlaywrightManager());
    const session = await adapter.newChat(page.mainFrame());

    expect(session.serviceId).toBe('grok');
    expect(session.title).toBeNull();
    expect(session.messages()).toHaveLength(0);
  });
});
