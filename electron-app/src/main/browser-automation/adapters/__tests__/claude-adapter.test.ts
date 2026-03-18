/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for ClaudeAdapter.
 * Tests login verification, chat management, streaming, artifacts, and extended thinking
 * against mock Claude pages.
 */

import { test, expect } from '@playwright/test';
import type { Frame, ElementHandle, Page, Browser, BrowserContext } from 'playwright';
import { chromium } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { ClaudeAdapter } from '../claude/index.js';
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
 * Configuration for Claude mock page.
 */
interface ClaudeConfig {
  loggedIn: boolean;
  username: string;
  chats: number;
  responseDelay: number;
  wordDelay: number;
  streamWords: boolean;
  currentModel: string;
  webSearchEnabled: boolean;
  thinkingEnabled: boolean;
  thinkingBudget: number;
  hasArtifacts: boolean;
}

/**
 * Configuration for Claude chat page with messages.
 */
interface ClaudeChatPageConfig {
  chatId: string;
  messages: number;
  loggedIn: boolean;
  username: string;
  responseDelay: number;
  wordDelay: number;
  streamWords: boolean;
  currentModel: string;
  webSearchEnabled: boolean;
  thinkingEnabled: boolean;
  hasArtifacts: boolean;
}

/**
 * Parse Claude config from URL query params.
 */
function parseClaudeConfig(urlString: string): ClaudeConfig {
  const url = new URL(urlString, 'http://localhost');
  const params = url.searchParams;
  return {
    loggedIn: params.get('logged_in') !== 'false',
    username: params.get('username') ?? 'TestUser',
    chats: parseInt(params.get('chats') ?? '2', 10),
    responseDelay: parseInt(params.get('response_delay') ?? '100', 10),
    wordDelay: parseInt(params.get('word_delay') ?? '20', 10),
    streamWords: params.get('stream_words') !== 'false',
    currentModel: params.get('model') ?? 'sonnet',
    webSearchEnabled: params.get('web_search') === 'true',
    thinkingEnabled: params.get('thinking') === 'true',
    thinkingBudget: parseInt(params.get('thinking_budget') ?? '10000', 10),
    hasArtifacts: params.get('artifacts') === 'true',
  };
}

/**
 * Parse Claude chat page config from URL path and query params.
 */
function parseClaudeChatPageConfig(urlString: string): ClaudeChatPageConfig {
  const url = new URL(urlString, 'http://localhost');
  const params = url.searchParams;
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
    currentModel: params.get('model') ?? 'sonnet',
    webSearchEnabled: params.get('web_search') === 'true',
    thinkingEnabled: params.get('thinking') === 'true',
    hasArtifacts: params.get('artifacts') === 'true',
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
    items.push(`<a href="/chat/${uuid}" data-testid="conversation-item">${title}</a>`);
  }
  return items.join('\n');
}

/**
 * Generate mock chat messages for the chat page.
 */
function generateChatMessages(count: number, hasArtifacts: boolean = false): string {
  if (count <= 0) {
    return '';
  }

  const messages: string[] = [];
  for (let i = 1; i <= count; i++) {
    // User message
    messages.push(
      `<div class="message" data-message-role="user" data-message-id="user-msg-${i}">User message ${i}: This is a test question.</div>`,
    );
    // Assistant message (with optional artifact)
    let artifactHtml = '';
    if (hasArtifacts && i === count) {
      artifactHtml = `
        <div data-testid="artifact-container" data-artifact-id="artifact-${i}" data-artifact-type="code">
          <div data-testid="artifact-title">Test Artifact</div>
          <div data-testid="artifact-content">console.log('Hello, world!');</div>
        </div>`;
    }
    messages.push(
      `<div class="message" data-message-role="assistant" data-message-id="assistant-msg-${i}">
        Assistant response ${i}: This is a test answer.
        ${artifactHtml}
      </div>`,
    );
  }
  return messages.join('\n');
}

/**
 * Available models for the mock model selector.
 */
const MOCK_MODELS = [
  { id: 'opus', displayName: 'Claude Opus' },
  { id: 'sonnet', displayName: 'Claude Sonnet' },
  { id: 'haiku', displayName: 'Claude Haiku' },
];

/**
 * Generate the model selector dropdown HTML.
 */
function generateModelSelector(currentModelId: string): string {
  const currentModel = MOCK_MODELS.find(m => m.id === currentModelId) ?? MOCK_MODELS[1];

  const modelOptions = MOCK_MODELS.map(
    model =>
      `<div class="model-option" data-testid="model-option-${model.id}" data-model-id="${model.id}">${model.displayName}</div>`,
  ).join('\n');

  return `
    <div class="model-selector">
      <button
        data-testid="model-selector"
        data-current-model="${currentModel.id}"
        aria-label="Select model"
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
      var modelSelectorBtn = document.querySelector('[data-testid="model-selector"]');
      var modelDropdown = document.querySelector('.model-dropdown');

      if (modelSelectorBtn && modelDropdown) {
        modelSelectorBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();
          var isExpanded = modelSelectorBtn.getAttribute('aria-expanded') === 'true';
          modelSelectorBtn.setAttribute('aria-expanded', isExpanded ? 'false' : 'true');
          modelDropdown.style.display = isExpanded ? 'none' : 'block';
        });

        var modelOptions = document.querySelectorAll('.model-option');
        modelOptions.forEach(function(option) {
          option.addEventListener('click', function(e) {
            e.preventDefault();
            e.stopPropagation();
            var modelId = option.getAttribute('data-model-id');
            var displayName = option.textContent;

            modelSelectorBtn.setAttribute('data-current-model', modelId);
            modelSelectorBtn.textContent = displayName;

            modelSelectorBtn.setAttribute('aria-expanded', 'false');
            modelDropdown.style.display = 'none';
          });
        });

        document.addEventListener('click', function(e) {
          if (!modelSelectorBtn.contains(e.target) && !modelDropdown.contains(e.target)) {
            modelSelectorBtn.setAttribute('aria-expanded', 'false');
            modelDropdown.style.display = 'none';
          }
        });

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
 * Generate the thinking toggle HTML.
 */
function generateThinkingToggle(enabled: boolean): string {
  return `
    <button
      data-testid="thinking-toggle"
      class="thinking-toggle${enabled ? ' active' : ''}"
      aria-pressed="${enabled}"
      aria-label="Toggle extended thinking"
    >
      Thinking
    </button>
  `;
}

/**
 * Generate JavaScript for the thinking toggle interaction.
 */
function generateThinkingToggleScript(): string {
  return `
      var thinkingToggleBtn = document.querySelector('[data-testid="thinking-toggle"]');

      if (thinkingToggleBtn) {
        thinkingToggleBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();

          var isPressed = thinkingToggleBtn.getAttribute('aria-pressed') === 'true';
          thinkingToggleBtn.setAttribute('aria-pressed', isPressed ? 'false' : 'true');

          if (isPressed) {
            thinkingToggleBtn.classList.remove('active');
          } else {
            thinkingToggleBtn.classList.add('active');
          }
        });
      }
  `;
}

/**
 * Generate the web search toggle HTML.
 */
function generateWebSearchToggle(enabled: boolean): string {
  return `
    <button
      class="web-search-toggle${enabled ? ' active' : ''}"
      aria-pressed="${enabled}"
      aria-label="Toggle web search"
    >
      Web
    </button>
  `;
}

/**
 * Generate JavaScript for the web search toggle interaction.
 */
function generateWebSearchToggleScript(): string {
  return `
      var webSearchToggleBtn = document.querySelector('.web-search-toggle');

      if (webSearchToggleBtn) {
        webSearchToggleBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();

          var isPressed = webSearchToggleBtn.getAttribute('aria-pressed') === 'true';
          webSearchToggleBtn.setAttribute('aria-pressed', isPressed ? 'false' : 'true');

          if (isPressed) {
            webSearchToggleBtn.classList.remove('active');
          } else {
            webSearchToggleBtn.classList.add('active');
          }
        });
      }
  `;
}

/**
 * Generate Claude mock page HTML.
 */
function claudePageHtml(config: ClaudeConfig): string {
  const authSection = config.loggedIn
    ? `<button data-testid="user-menu" aria-label="Open user menu">
        <span class="user-avatar"></span>
        <span>${config.username}</span>
      </button>`
    : `<button data-testid="login-with-google">Log in with Google</button>
       <button>Sign up</button>`;

  const chatItemsHtml = config.loggedIn ? generateChatItems(config.chats) : '';
  const modelSelectorHtml = config.loggedIn ? generateModelSelector(config.currentModel) : '';
  const thinkingToggleHtml = config.loggedIn ? generateThinkingToggle(config.thinkingEnabled) : '';
  const webSearchToggleHtml = config.loggedIn
    ? generateWebSearchToggle(config.webSearchEnabled)
    : '';

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Claude</title>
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
  .thinking-toggle, .web-search-toggle {
    padding: 8px 16px;
    border: 1px solid #ccc;
    border-radius: 4px;
    background: white;
    cursor: pointer;
    margin-right: 5px;
  }
  .thinking-toggle.active, .web-search-toggle.active {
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
  .message[data-message-role="assistant"] {
    background: #e8f5e9;
  }
  [data-testid="artifact-container"] {
    border: 1px solid #ccc;
    padding: 10px;
    margin-top: 10px;
    border-radius: 4px;
    background: #fafafa;
  }
</style>
</head>
<body>
  <header>
    <div class="logo">Claude</div>
    ${modelSelectorHtml}
    <div class="feature-toggles">
      ${thinkingToggleHtml}
      ${webSearchToggleHtml}
    </div>
    <div class="auth-buttons">${authSection}</div>
  </header>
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
    <div contenteditable="true" id="prompt-textarea" data-testid="prompt-textarea" class="ProseMirror" placeholder="Message Claude..."></div>
    <button id="send-button" data-testid="send-button" aria-label="Send">Send</button>
    <button id="stop-button" data-testid="stop-button" aria-label="Stop" style="display:none">Stop</button>
  </main>
  <script>
    (function() {
      var RESPONSE_DELAY = ${config.responseDelay};
      var WORD_DELAY = ${config.wordDelay};
      var STREAM_WORDS = ${config.streamWords};
      var THINKING_ENABLED = ${config.thinkingEnabled};
      var HAS_ARTIFACTS = ${config.hasArtifacts};
      var stopRequested = false;
      var currentStreamInterval = null;

      ${generateModelSelectorScript()}

      ${generateThinkingToggleScript()}

      ${generateWebSearchToggleScript()}

      var newChatBtn = document.querySelector('[data-testid="new-chat-button"]');
      if (newChatBtn) {
        newChatBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var messagesContainer = document.getElementById('messages');
          if (messagesContainer) { messagesContainer.innerHTML = ''; }
          var promptTextarea = document.getElementById('prompt-textarea');
          if (promptTextarea) { promptTextarea.textContent = ''; }
          window.history.pushState({}, '', '/claude/new');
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
          if (prompt.toLowerCase().includes('artifact') || prompt.toLowerCase().includes('code')) {
            response = 'Here is your code:';
          }

          // Check if thinking is enabled
          var thinkingToggle = document.querySelector('[data-testid="thinking-toggle"]');
          var isThinkingEnabled = thinkingToggle && thinkingToggle.getAttribute('aria-pressed') === 'true';

          // Create assistant message container
          var assistantMsgId = 'assistant-msg-' + Date.now();
          var assistantMsg = document.createElement('div');
          assistantMsg.className = 'message';
          assistantMsg.setAttribute('data-message-role', 'assistant');
          assistantMsg.setAttribute('data-message-id', assistantMsgId);

          // Add thinking section if enabled
          if (isThinkingEnabled) {
            var thinkingDiv = document.createElement('div');
            thinkingDiv.setAttribute('data-testid', 'thinking-content');
            thinkingDiv.className = 'thinking-container';
            thinkingDiv.textContent = 'Let me think about this... First, I will analyze the question. Then, I will formulate a response.';
            assistantMsg.appendChild(thinkingDiv);
          }

          if (STREAM_WORDS) {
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

                // Add artifact if requested
                if (HAS_ARTIFACTS || prompt.toLowerCase().includes('artifact')) {
                  var artifactDiv = document.createElement('div');
                  artifactDiv.setAttribute('data-testid', 'artifact-container');
                  artifactDiv.setAttribute('data-artifact-id', 'artifact-' + Date.now());
                  artifactDiv.setAttribute('data-artifact-type', 'code');
                  artifactDiv.innerHTML = '<div data-testid="artifact-title">Generated Code</div><div data-testid="artifact-content">console.log(\\'Hello, world!\\');</div>';
                  assistantMsg.appendChild(artifactDiv);
                }

                stopBtn.style.display = 'none';
                return;
              }

              displayedWords.push(words[wordIndex]);
              textNode.textContent = displayedWords.join(' ');
              wordIndex++;
            }, WORD_DELAY);
          } else {
            setTimeout(function() {
              assistantMsg.textContent = response;
              messagesContainer.appendChild(assistantMsg);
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
 * Generate Claude chat page HTML with messages.
 */
function claudeChatPageHtml(config: ClaudeChatPageConfig): string {
  const authSection = config.loggedIn
    ? `<button data-testid="user-menu" aria-label="Open user menu">
        <span class="user-avatar"></span>
        <span>${config.username}</span>
      </button>`
    : `<button data-testid="login-with-google">Log in with Google</button>
       <button>Sign up</button>`;

  const chatTitle = `Chat ${config.chatId}`;
  const messagesHtml = generateChatMessages(config.messages, config.hasArtifacts);
  const modelSelectorHtml = config.loggedIn ? generateModelSelector(config.currentModel) : '';
  const thinkingToggleHtml = config.loggedIn ? generateThinkingToggle(config.thinkingEnabled) : '';
  const webSearchToggleHtml = config.loggedIn
    ? generateWebSearchToggle(config.webSearchEnabled)
    : '';

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>${chatTitle} | Claude</title>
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
  .thinking-toggle, .web-search-toggle {
    padding: 8px 16px;
    border: 1px solid #ccc;
    border-radius: 4px;
    background: white;
    cursor: pointer;
    margin-right: 5px;
  }
  .thinking-toggle.active, .web-search-toggle.active {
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
  .message[data-message-role="assistant"] {
    background: #e8f5e9;
  }
  [data-testid="artifact-container"] {
    border: 1px solid #ccc;
    padding: 10px;
    margin-top: 10px;
    border-radius: 4px;
    background: #fafafa;
  }
</style>
</head>
<body>
  <header>
    <div class="logo">Claude</div>
    ${modelSelectorHtml}
    <div class="feature-toggles">
      ${thinkingToggleHtml}
      ${webSearchToggleHtml}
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
    <div contenteditable="true" id="prompt-textarea" data-testid="prompt-textarea" class="ProseMirror" placeholder="Message Claude..."></div>
    <button id="send-button" data-testid="send-button" aria-label="Send">Send</button>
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

      ${generateThinkingToggleScript()}

      ${generateWebSearchToggleScript()}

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
          window.history.pushState({}, '', '/claude/new');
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

          // Create assistant message container
          var assistantMsgId = 'assistant-msg-' + Date.now();
          var assistantMsg = document.createElement('div');
          assistantMsg.className = 'message';
          assistantMsg.setAttribute('data-message-role', 'assistant');
          assistantMsg.setAttribute('data-message-id', assistantMsgId);

          if (STREAM_WORDS) {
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

              displayedWords.push(words[wordIndex]);
              textNode.textContent = displayedWords.join(' ');
              wordIndex++;
            }, WORD_DELAY);
          } else {
            setTimeout(function() {
              assistantMsg.textContent = response;
              messagesContainer.appendChild(assistantMsg);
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
 * Generate Claude settings page HTML.
 */
function claudeSettingsPageHtml(loggedIn: boolean, username: string): string {
  const authSection = loggedIn
    ? `<button data-testid="user-menu" aria-label="Open user menu">
        <span class="user-avatar"></span>
        <span>${username}</span>
      </button>`
    : `<button data-testid="login-with-google">Log in with Google</button>
       <button>Sign up</button>`;

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Settings | Claude</title></head>
<body>
  <header>
    <div class="logo">Claude</div>
    <div class="auth-buttons">${authSection}</div>
  </header>
  <main data-testid="settings-page">
    <h1>Settings</h1>
    ${
      loggedIn
        ? `
    <div class="settings-section">
      <h2>Account</h2>
      <div>Email: ${username}@example.com</div>
    </div>`
        : `
    <div class="login-prompt">
      <h2>Please log in</h2>
      <button data-testid="login-with-google">Log in with Google</button>
    </div>`
    }
  </main>
</body>
</html>`;
}

/**
 * Generate Claude privacy/export settings page HTML.
 */
function claudePrivacySettingsPageHtml(loggedIn: boolean, username: string): string {
  const authSection = loggedIn
    ? `<button data-testid="user-menu" aria-label="Open user menu">
        <span class="user-avatar"></span>
        <span>${username}</span>
      </button>`
    : `<button data-testid="login-with-google">Log in with Google</button>`;

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Privacy Settings | Claude</title>
<style>
  .settings-page { max-width: 800px; margin: 0 auto; padding: 20px; }
  .settings-section { margin-bottom: 30px; padding: 20px; border: 1px solid #e0e0e0; border-radius: 8px; }
  .export-button { background-color: #8b5cf6; color: white; border: none; padding: 12px 24px; border-radius: 6px; cursor: pointer; }
</style>
</head>
<body>
  <header>
    <div class="logo">Claude</div>
    <div class="auth-buttons">${authSection}</div>
  </header>
  <main class="settings-page" data-testid="privacy-settings">
    <h1>Privacy Settings</h1>
    ${
      loggedIn
        ? `
    <div class="settings-section">
      <h2>Export Data</h2>
      <p>Export your conversation history and data.</p>
      <button class="export-button">Export</button>
    </div>`
        : `
    <div class="login-prompt">
      <h2>Please log in</h2>
      <button data-testid="login-with-google">Log in with Google</button>
    </div>`
    }
  </main>
</body>
</html>`;
}

/**
 * Start a minimal mock server for Claude testing.
 */
function startMockServer(port = 0): Promise<MockServer> {
  const server = http.createServer((req: IncomingMessage, res: ServerResponse) => {
    const url = req.url || '/';

    // Parse logged_in from query params
    const urlObj = new URL(url, 'http://localhost');
    const params = urlObj.searchParams;
    const loggedIn = params.get('logged_in') !== 'false';
    const username = params.get('username') ?? 'TestUser';

    // Privacy/export settings page
    if (url.startsWith('/claude/settings/privacy')) {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(claudePrivacySettingsPageHtml(loggedIn, username));
      return;
    }

    // General settings page
    if (url.startsWith('/claude/settings')) {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(claudeSettingsPageHtml(loggedIn, username));
      return;
    }

    // Chat page with messages: /chat/{chatId}
    if (url.match(/^\/chat\/[^/?#]+/)) {
      const config = parseClaudeChatPageConfig(url);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(claudeChatPageHtml(config));
      return;
    }

    // New chat page
    if (url.startsWith('/claude/new') || url.startsWith('/new')) {
      const config = parseClaudeConfig(url);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(claudePageHtml(config));
      return;
    }

    // Main Claude page
    if (url.startsWith('/claude')) {
      const config = parseClaudeConfig(url);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(claudePageHtml(config));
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

test.describe('ClaudeAdapter - Properties', () => {
  test('has correct serviceId', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    expect(adapter.serviceId).toBe('claude');
  });

  test('has correct displayName', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    expect(adapter.displayName).toBe('Claude');
  });

  test('has correct primaryUrl', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    expect(adapter.primaryUrl).toBe('https://claude.ai');
  });

  test('supports expected features', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());

    // Features that should be supported
    expect(adapter.supports(ChatFeature.WebSearch)).toBe(true);
    expect(adapter.supports(ChatFeature.FileUpload)).toBe(true);
    expect(adapter.supports(ChatFeature.Artifacts)).toBe(true);
    expect(adapter.supports(ChatFeature.ChatHistory)).toBe(true);
    expect(adapter.supports(ChatFeature.ChatExport)).toBe(true);
    expect(adapter.supports(ChatFeature.ChatSharing)).toBe(true);

    // Features that are tier-dependent (not in base set)
    expect(adapter.supports(ChatFeature.ExtendedThinking)).toBe(false);
    expect(adapter.supports(ChatFeature.ModelSelection)).toBe(false);
    expect(adapter.supports(ChatFeature.McpIntegration)).toBe(false);
  });

  test('supportedFeatures returns correct set', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const features = adapter.supportedFeatures();

    expect(features.has(ChatFeature.WebSearch)).toBe(true);
    expect(features.has(ChatFeature.FileUpload)).toBe(true);
    expect(features.has(ChatFeature.Artifacts)).toBe(true);
    expect(features.size).toBe(6);
  });

  test('availableModels returns expected models', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const models = adapter.availableModels();

    expect(models.length).toBe(3);

    // Check Claude Opus (paid, with ExtendedThinking)
    const opus = models.find(m => m.id === 'opus');
    expect(opus).toBeDefined();
    expect(opus!.displayName).toBe('Claude Opus');
    expect(opus!.requiresPaid).toBe(true);
    expect(opus!.modelFeatures.has(ChatFeature.ExtendedThinking)).toBe(true);

    // Check Claude Sonnet (free, with ExtendedThinking)
    const sonnet = models.find(m => m.id === 'sonnet');
    expect(sonnet).toBeDefined();
    expect(sonnet!.displayName).toBe('Claude Sonnet');
    expect(sonnet!.requiresPaid).toBe(false);
    expect(sonnet!.modelFeatures.has(ChatFeature.ExtendedThinking)).toBe(true);

    // Check Claude Haiku (free, no ExtendedThinking)
    const haiku = models.find(m => m.id === 'haiku');
    expect(haiku).toBeDefined();
    expect(haiku!.displayName).toBe('Claude Haiku');
    expect(haiku!.requiresPaid).toBe(false);
    expect(haiku!.modelFeatures.has(ChatFeature.ExtendedThinking)).toBe(false);
  });
});

test.describe('ClaudeAdapter - Selectors', () => {
  test('inputSelector returns valid selector for contenteditable', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const selector = adapter.inputSelector();

    expect(selector.primary).toBe('[data-testid="prompt-textarea"]');
    expect(selector.fallbacks).toContain('div[contenteditable="true"]');
    expect(selector.fallbacks).toContain('.ProseMirror');
  });

  test('submitSelector returns valid selector', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const selector = adapter.submitSelector();

    expect(selector.primary).toBe('[data-testid="send-button"]');
    expect(selector.fallbacks.length).toBeGreaterThan(0);
  });

  test('stopSelector returns valid selector', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const selector = adapter.stopSelector();

    expect(selector).not.toBeNull();
    expect(selector!.primary).toBe('[data-testid="stop-button"]');
  });

  test('responseContainerSelector returns valid selector', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const selector = adapter.responseContainerSelector();

    expect(selector.primary).toBe('[data-message-role="assistant"]');
  });

  test('sidebarSelector returns valid selector', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const selector = adapter.sidebarSelector();

    expect(selector.primary).toBe('[data-testid="conversation-list"]');
  });

  test('newChatSelector returns valid selector', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const selector = adapter.newChatSelector();

    expect(selector.primary).toBe('[data-testid="new-chat-button"]');
    expect(selector.fallbacks).toContain('a[href="/new"]');
  });

  test('chatItemSelector uses /chat/ URLs', () => {
    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const selector = adapter.chatItemSelector();

    expect(selector.fallbacks).toContain('a[href^="/chat/"]');
  });
});

test.describe('ClaudeAdapter - verifyLogin with mock Frame', () => {
  test('returns authenticated when user menu is present', async () => {
    const mockElement = createMockElement('user-menu', 'TestUser');
    const mockFrame = createMockFrame(new Map([[`[data-testid="user-menu"]`, mockElement]]));

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('authenticated');
  });

  test('returns authenticated when user avatar is present', async () => {
    const mockElement = createMockElement('avatar');
    const mockFrame = createMockFrame(new Map([[`.user-avatar`, mockElement]]));

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('authenticated');
  });

  test('returns not_authenticated when login button is present', async () => {
    const mockElement = createMockElement('login-btn');
    const mockFrame = createMockFrame(
      new Map([[`[data-testid="login-with-google"]`, mockElement]]),
    );

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('not_authenticated');
  });

  test('returns unknown when no indicators found', async () => {
    const mockFrame = createMockFrame(new Map());

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('unknown');
  });
});

test.describe('ClaudeAdapter - Integration with mock server', () => {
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
    await page.goto(`http://127.0.0.1:${mockServer.port}/claude?logged_in=true&username=TestUser`);

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('authenticated');
    if (status.status === 'authenticated') {
      expect(status.username).toBe('TestUser');
    }
  });

  test('verifyLogin detects unauthenticated state from mock server', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/claude?logged_in=false`);

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('not_authenticated');
  });

  test('listChats returns chat items from sidebar', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/claude?logged_in=true&chats=3`);

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame(), {});

    expect(chats.length).toBe(3);
    expect(chats[0].id).toBe('chat-uuid-1');
    expect(chats[0].title).toBe('Chat 1 Title');
    expect(chats[0].url).toBe('/chat/chat-uuid-1');
  });

  test('listChats respects limit option', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/claude?logged_in=true&chats=5`);

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const chats = await adapter.listChats(page.mainFrame(), { limit: 2 });

    expect(chats.length).toBe(2);
  });

  test('loadChat navigates to chat and loads messages', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/claude`);

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const session = await adapter.loadChat(page.mainFrame(), 'test-chat?messages=2');

    const messages = session.messages();
    expect(messages.length).toBe(4); // 2 pairs = 4 messages
    expect(messages.some(m => m.role === MessageRole.User)).toBe(true);
    expect(messages.some(m => m.role === MessageRole.Assistant)).toBe(true);
  });

  test('newChat creates a new conversation', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/claude?logged_in=true`);

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const session = await adapter.newChat(page.mainFrame());

    expect(session.messages()).toHaveLength(0);
    expect(session.id).toContain('new-chat');
  });

  test('enumerateMessages extracts messages from chat page', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/chat/test-chat?messages=2`);

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const messages = await adapter.enumerateMessages(page.mainFrame());

    expect(messages.length).toBe(4);

    const userMessages = messages.filter(m => m.role === MessageRole.User);
    const assistantMessages = messages.filter(m => m.role === MessageRole.Assistant);

    expect(userMessages.length).toBe(2);
    expect(assistantMessages.length).toBe(2);
    expect(userMessages[0].content).toContain('User message 1');
    expect(assistantMessages[0].content).toContain('Assistant response 1');
  });

  test('submitPrompt yields streaming events', async () => {
    await page.goto(
      `http://127.0.0.1:${mockServer.port}/claude?logged_in=true&word_delay=10&stream_words=true`,
    );

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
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
      `http://127.0.0.1:${mockServer.port}/claude?logged_in=true&word_delay=10&stream_words=true`,
    );

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const response = await adapter.submitAndWait(page.mainFrame(), 'What is 2 + 2?', {
      timeout: 30000,
    });

    expect(response.content).toBeTruthy();
    expect(response.content).toContain('4');
  });

  test('model selection works', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/claude?logged_in=true&model=sonnet`);

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());

    // Get current model
    const currentModel = await adapter.currentModel(page.mainFrame());
    expect(currentModel).toBe('sonnet');

    // Select different model
    await adapter.selectModel(page.mainFrame(), 'haiku');

    // Verify new model is selected
    const newModel = await adapter.currentModel(page.mainFrame());
    expect(newModel).toBe('haiku');
  });

  test('artifact detection works', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/chat/test-chat?messages=2&artifacts=true`);

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const artifacts = await adapter.listArtifacts(page.mainFrame());

    expect(artifacts.length).toBeGreaterThan(0);
    expect(artifacts[0].artifactType.type).toBe('code');
    expect(artifacts[0].title).toBe('Test Artifact');
  });

  test('export chat navigates to privacy settings', async () => {
    await page.goto(`http://127.0.0.1:${mockServer.port}/claude?logged_in=true`);

    const adapter = new ClaudeAdapter(createMockPlaywrightManager());
    const result = await adapter.exportChat(page.mainFrame(), 'any-chat', { type: 'json' });

    expect(result.format.type).toBe('json');
    expect(result.content).toContain('export_available');
  });
});
