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
import { ChatFeature, MessageRole, type ChatStreamEvent } from '../types.js';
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
  responseDelay: number;
  /** Delay between words during streaming (ms). Default: 20 */
  wordDelay: number;
  /** Whether to stream word-by-word (true) or add full response at once (false) */
  streamWords: boolean;
  /** Currently selected model ID. Default: 'gpt-4o' */
  currentModel: string;
  /** Whether web search is enabled. Default: false */
  webSearchEnabled: boolean;
  /** Whether Agent Mode is enabled. Default: false (Plus/Pro feature) */
  agentModeEnabled: boolean;
  /** Whether Deep Research mode is enabled. Default: false (Plus/Pro feature) */
  researchModeEnabled: boolean;
}

/**
 * Configuration for ChatGPT chat page with messages.
 */
interface ChatGptChatPageConfig {
  chatId: string;
  messages: number;
  loggedIn: boolean;
  username: string;
  responseDelay: number;
  /** Delay between words during streaming (ms). Default: 20 */
  wordDelay: number;
  /** Whether to stream word-by-word (true) or add full response at once (false) */
  streamWords: boolean;
  /** Currently selected model ID. Default: 'gpt-4o' */
  currentModel: string;
  /** Whether web search is enabled. Default: false */
  webSearchEnabled: boolean;
  /** Whether Agent Mode is enabled. Default: false (Plus/Pro feature) */
  agentModeEnabled: boolean;
  /** Whether Deep Research mode is enabled. Default: false (Plus/Pro feature) */
  researchModeEnabled: boolean;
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
    responseDelay: parseInt(params.get('response_delay') ?? '100', 10),
    wordDelay: parseInt(params.get('word_delay') ?? '20', 10),
    streamWords: params.get('stream_words') !== 'false',
    currentModel: params.get('model') ?? 'gpt-4o',
    webSearchEnabled: params.get('web_search') === 'true',
    agentModeEnabled: params.get('agent_mode') === 'true',
    researchModeEnabled: params.get('research_mode') === 'true',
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
    responseDelay: parseInt(params.get('response_delay') ?? '100', 10),
    wordDelay: parseInt(params.get('word_delay') ?? '20', 10),
    streamWords: params.get('stream_words') !== 'false',
    currentModel: params.get('model') ?? 'gpt-4o',
    webSearchEnabled: params.get('web_search') === 'true',
    agentModeEnabled: params.get('agent_mode') === 'true',
    researchModeEnabled: params.get('research_mode') === 'true',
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
 * Available models for the mock model selector.
 * These match the models defined in ChatGptAdapter.availableModels().
 */
const MOCK_MODELS = [
  { id: 'gpt-4o', displayName: 'GPT-4o' },
  { id: 'gpt-4o-mini', displayName: 'GPT-4o mini' },
  { id: 'o1', displayName: 'o1' },
  { id: 'o3', displayName: 'o3' },
];

/**
 * Generate the model selector dropdown HTML.
 * Includes the button that shows the current model and a dropdown with all model options.
 *
 * @param currentModelId - The ID of the currently selected model
 * @returns HTML string for the model selector component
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
        data-testid="model-switcher-dropdown-button"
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
 * Handles opening/closing the dropdown and selecting models.
 */
function generateModelSelectorScript(): string {
  return `
      // Model selector functionality
      var modelSelectorBtn = document.querySelector('[data-testid="model-switcher-dropdown-button"]');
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
 * Generate the search toggle button HTML.
 * The button uses aria-pressed to indicate whether web search is enabled.
 *
 * @param enabled - Initial state of the toggle (true = enabled)
 * @returns HTML string for the search toggle button
 */
function generateSearchToggle(enabled: boolean): string {
  return `
    <div class="feature-toggles">
      <button
        class="search-toggle${enabled ? ' active' : ''}"
        aria-pressed="${enabled}"
        aria-label="Toggle web search"
      >
        Search
      </button>
    </div>
  `;
}

/**
 * Generate JavaScript for the search toggle interaction.
 * Handles clicking the toggle to enable/disable web search.
 */
function generateSearchToggleScript(): string {
  return `
      // Search toggle functionality
      var searchToggleBtn = document.querySelector('.search-toggle');

      if (searchToggleBtn) {
        searchToggleBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();

          // Toggle the aria-pressed state
          var isPressed = searchToggleBtn.getAttribute('aria-pressed') === 'true';
          searchToggleBtn.setAttribute('aria-pressed', isPressed ? 'false' : 'true');

          // Toggle the active class for visual feedback
          if (isPressed) {
            searchToggleBtn.classList.remove('active');
          } else {
            searchToggleBtn.classList.add('active');
          }
        });
      }
  `;
}

/**
 * Generate the Agent Mode toggle button HTML.
 * The button uses aria-pressed to indicate whether Agent Mode is enabled.
 * This is a Plus/Pro feature toggle.
 *
 * @param enabled - Initial state of the toggle (true = enabled)
 * @returns HTML string for the agent mode toggle button
 */
function generateAgentToggle(enabled: boolean): string {
  return `
    <button
      class="agent-toggle${enabled ? ' active' : ''}"
      aria-pressed="${enabled}"
      aria-label="Toggle agent mode"
    >
      Agent
    </button>
  `;
}

/**
 * Generate JavaScript for the Agent Mode toggle interaction.
 * Handles clicking the toggle to enable/disable Agent Mode.
 */
function generateAgentToggleScript(): string {
  return `
      // Agent mode toggle functionality
      var agentToggleBtn = document.querySelector('.agent-toggle');

      if (agentToggleBtn) {
        agentToggleBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();

          // Toggle the aria-pressed state
          var isPressed = agentToggleBtn.getAttribute('aria-pressed') === 'true';
          agentToggleBtn.setAttribute('aria-pressed', isPressed ? 'false' : 'true');

          // Toggle the active class for visual feedback
          if (isPressed) {
            agentToggleBtn.classList.remove('active');
          } else {
            agentToggleBtn.classList.add('active');
          }
        });
      }
  `;
}

/**
 * Generate the Research Mode toggle button HTML.
 * The button uses aria-pressed to indicate whether Deep Research is enabled.
 * This is a Plus/Pro feature toggle.
 *
 * @param enabled - Initial state of the toggle (true = enabled)
 * @returns HTML string for the research mode toggle button
 */
function generateResearchToggle(enabled: boolean): string {
  return `
    <button
      class="research-toggle${enabled ? ' active' : ''}"
      aria-pressed="${enabled}"
      aria-label="Toggle deep research"
    >
      Research
    </button>
  `;
}

/**
 * Generate JavaScript for the Research Mode toggle interaction.
 * Handles clicking the toggle to enable/disable Deep Research.
 */
function generateResearchToggleScript(): string {
  return `
      // Research mode toggle functionality
      var researchToggleBtn = document.querySelector('.research-toggle');

      if (researchToggleBtn) {
        researchToggleBtn.addEventListener('click', function(e) {
          e.preventDefault();
          e.stopPropagation();

          // Toggle the aria-pressed state
          var isPressed = researchToggleBtn.getAttribute('aria-pressed') === 'true';
          researchToggleBtn.setAttribute('aria-pressed', isPressed ? 'false' : 'true');

          // Toggle the active class for visual feedback
          if (isPressed) {
            researchToggleBtn.classList.remove('active');
          } else {
            researchToggleBtn.classList.add('active');
          }
        });
      }
  `;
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
  const modelSelectorHtml = config.loggedIn ? generateModelSelector(config.currentModel) : '';
  const searchToggleHtml = config.loggedIn ? generateSearchToggle(config.webSearchEnabled) : '';
  const agentToggleHtml = config.loggedIn ? generateAgentToggle(config.agentModeEnabled) : '';
  const researchToggleHtml = config.loggedIn
    ? generateResearchToggle(config.researchModeEnabled)
    : '';

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>ChatGPT</title>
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
  .search-toggle, .agent-toggle, .research-toggle {
    padding: 8px 16px;
    border: 1px solid #ccc;
    border-radius: 4px;
    background: white;
    cursor: pointer;
    margin-right: 5px;
  }
  .search-toggle.active, .agent-toggle.active, .research-toggle.active {
    background: #e0f7fa;
    border-color: #00bcd4;
  }
</style>
</head>
<body>
  <header>
    <div class="logo">ChatGPT</div>
    ${modelSelectorHtml}
    <div class="feature-toggles">
      ${searchToggleHtml}
      ${agentToggleHtml}
      ${researchToggleHtml}
    </div>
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
      var RESPONSE_DELAY = ${config.responseDelay};
      var WORD_DELAY = ${config.wordDelay};
      var STREAM_WORDS = ${config.streamWords};
      var stopRequested = false;
      var currentStreamInterval = null;

      ${generateModelSelectorScript()}

      ${generateSearchToggleScript()}

      ${generateAgentToggleScript()}

      ${generateResearchToggleScript()}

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

      // Handle send button click - simulate streaming
      var sendBtn = document.getElementById('send-button');
      var stopBtn = document.getElementById('stop-button');
      var messagesContainer = document.getElementById('messages');
      var promptTextarea = document.getElementById('prompt-textarea');

      if (sendBtn && stopBtn && messagesContainer && promptTextarea) {
        sendBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var prompt = promptTextarea.value.trim();
          if (!prompt) return;

          stopRequested = false;

          // Add user message
          var userMsgId = 'user-msg-' + Date.now();
          var userMsg = document.createElement('div');
          userMsg.className = 'message';
          userMsg.setAttribute('data-message-author-role', 'user');
          userMsg.setAttribute('data-message-id', userMsgId);
          userMsg.textContent = prompt;
          messagesContainer.appendChild(userMsg);

          // Clear input
          promptTextarea.value = '';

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

          // Create assistant message container
          var assistantMsgId = 'assistant-msg-' + Date.now();
          var assistantMsg = document.createElement('div');
          assistantMsg.className = 'message';
          assistantMsg.setAttribute('data-message-author-role', 'assistant');
          assistantMsg.setAttribute('data-message-id', assistantMsgId);

          if (prompt.toLowerCase().includes('status placeholder test')) {
            assistantMsg.innerHTML =
              '<div role="status">Producing the brief in the required format, grounded in /app.</div>' +
              '<button type="button">Stop research</button>';
            messagesContainer.appendChild(assistantMsg);

            setTimeout(function() {
              stopBtn.style.display = 'none';
            }, 150);

            setTimeout(function() {
              assistantMsg.innerHTML =
                '<div class="markdown">Technical Approach\\n- Inspect /app/main.db and /app/main.db-wal.\\n\\nVerification Plan\\n- Confirm recovered.json has 11 sorted rows.</div>' +
                '<button aria-hidden="true" type="button">Copy</button>';
            }, 2600);
            return;
          }

          if (prompt.toLowerCase().includes('status only timeout test')) {
            assistantMsg.innerHTML =
              '<div role="status">Producing the brief in the required format, grounded in /app.</div>' +
              '<button type="button">Stop research</button>';
            messagesContainer.appendChild(assistantMsg);

            setTimeout(function() {
              stopBtn.style.display = 'none';
            }, 150);
            return;
          }

          if (STREAM_WORDS) {
            // Stream word-by-word for testing MutationObserver
            // Create a text node that we'll update incrementally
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
              // Update via textContent to trigger characterData mutation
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
  const modelSelectorHtml = config.loggedIn ? generateModelSelector(config.currentModel) : '';
  const searchToggleHtml = config.loggedIn ? generateSearchToggle(config.webSearchEnabled) : '';
  const agentToggleHtml = config.loggedIn ? generateAgentToggle(config.agentModeEnabled) : '';
  const researchToggleHtml = config.loggedIn
    ? generateResearchToggle(config.researchModeEnabled)
    : '';

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>${chatTitle} | ChatGPT</title>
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
  .search-toggle, .agent-toggle, .research-toggle {
    padding: 8px 16px;
    border: 1px solid #ccc;
    border-radius: 4px;
    background: white;
    cursor: pointer;
    margin-right: 5px;
  }
  .search-toggle.active, .agent-toggle.active, .research-toggle.active {
    background: #e0f7fa;
    border-color: #00bcd4;
  }
</style>
</head>
<body>
  <header>
    <div class="logo">ChatGPT</div>
    ${modelSelectorHtml}
    <div class="feature-toggles">
      ${searchToggleHtml}
      ${agentToggleHtml}
      ${researchToggleHtml}
    </div>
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
      var RESPONSE_DELAY = ${config.responseDelay};
      var WORD_DELAY = ${config.wordDelay};
      var STREAM_WORDS = ${config.streamWords};
      var stopRequested = false;
      var currentStreamInterval = null;

      ${generateModelSelectorScript()}

      ${generateSearchToggleScript()}

      ${generateAgentToggleScript()}

      ${generateResearchToggleScript()}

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

      // Handle send button click - simulate streaming
      var sendBtn = document.getElementById('send-button');
      var stopBtn = document.getElementById('stop-button');
      var messagesContainer = document.getElementById('messages');
      var promptTextarea = document.getElementById('prompt-textarea');

      if (sendBtn && stopBtn && messagesContainer && promptTextarea) {
        sendBtn.addEventListener('click', function(e) {
          e.preventDefault();
          var prompt = promptTextarea.value.trim();
          if (!prompt) return;

          stopRequested = false;

          // Add user message
          var userMsgId = 'user-msg-' + Date.now();
          var userMsg = document.createElement('div');
          userMsg.className = 'message';
          userMsg.setAttribute('data-message-author-role', 'user');
          userMsg.setAttribute('data-message-id', userMsgId);
          userMsg.textContent = prompt;
          messagesContainer.appendChild(userMsg);

          // Clear input
          promptTextarea.value = '';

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

          // Create assistant message container
          var assistantMsgId = 'assistant-msg-' + Date.now();
          var assistantMsg = document.createElement('div');
          assistantMsg.className = 'message';
          assistantMsg.setAttribute('data-message-author-role', 'assistant');
          assistantMsg.setAttribute('data-message-id', assistantMsgId);

          if (prompt.toLowerCase().includes('status placeholder test')) {
            assistantMsg.innerHTML =
              '<div role="status">Producing the brief in the required format, grounded in /app.</div>' +
              '<button type="button">Stop research</button>';
            messagesContainer.appendChild(assistantMsg);

            setTimeout(function() {
              stopBtn.style.display = 'none';
            }, 150);

            setTimeout(function() {
              assistantMsg.innerHTML =
                '<div class="markdown">Technical Approach\\n- Inspect /app/main.db and /app/main.db-wal.\\n\\nVerification Plan\\n- Confirm recovered.json has 11 sorted rows.</div>' +
                '<button aria-hidden="true" type="button">Copy</button>';
            }, 2600);
            return;
          }

          if (prompt.toLowerCase().includes('status only timeout test')) {
            assistantMsg.innerHTML =
              '<div role="status">Producing the brief in the required format, grounded in /app.</div>' +
              '<button type="button">Stop research</button>';
            messagesContainer.appendChild(assistantMsg);

            setTimeout(function() {
              stopBtn.style.display = 'none';
            }, 150);
            return;
          }

          if (STREAM_WORDS) {
            // Stream word-by-word for testing MutationObserver
            // Create a text node that we'll update incrementally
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
              // Update via textContent to trigger characterData mutation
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
 * Start a minimal mock server for ChatGPT testing.
 */
/**
 * Configuration for DataControls settings page.
 */
interface DataControlsConfig {
  loggedIn: boolean;
  username: string;
}

/**
 * Parse DataControls settings page config from URL query params.
 */
function parseDataControlsConfig(urlString: string): DataControlsConfig {
  const url = new URL(urlString, 'http://localhost');
  const params = url.searchParams;
  return {
    loggedIn: params.get('logged_in') !== 'false',
    username: params.get('username') ?? 'TestUser',
  };
}

/**
 * Generate ChatGPT Data Controls settings page HTML.
 * This page contains the Export button for exporting chat data.
 */
function dataControlsPageHtml(config: DataControlsConfig): string {
  const authSection = config.loggedIn
    ? `<button data-testid="profile-button" aria-label="Open profile menu">
        <img alt="User avatar" src="" />
        <span>${config.username}</span>
      </button>`
    : `<button data-testid="login-button">Log in</button>
       <button>Sign up</button>`;

  return `<!doctype html>
<html>
<head><meta charset="utf-8"><title>Data Controls | ChatGPT Settings</title>
<style>
  .settings-page {
    max-width: 800px;
    margin: 0 auto;
    padding: 20px;
  }
  .settings-section {
    margin-bottom: 30px;
    padding: 20px;
    border: 1px solid #e0e0e0;
    border-radius: 8px;
  }
  .settings-section h2 {
    margin-top: 0;
    color: #333;
  }
  .settings-section p {
    color: #666;
    margin-bottom: 15px;
  }
  .export-button {
    background-color: #10a37f;
    color: white;
    border: none;
    padding: 12px 24px;
    border-radius: 6px;
    cursor: pointer;
    font-size: 14px;
  }
  .export-button:hover {
    background-color: #0d8a6c;
  }
  .delete-button {
    background-color: #dc3545;
    color: white;
    border: none;
    padding: 12px 24px;
    border-radius: 6px;
    cursor: pointer;
    font-size: 14px;
  }
</style>
</head>
<body>
  <header>
    <div class="logo">ChatGPT</div>
    <div class="auth-buttons">${authSection}</div>
  </header>
  <div class="settings-page" data-testid="settings-page">
    <h1>Data Controls</h1>

    <div class="settings-section">
      <h2>Export Data</h2>
      <p>Export your ChatGPT data, including your conversations and any other data associated with your account. This will send an email to your registered email address with a link to download your data.</p>
      <button class="export-button">Export</button>
    </div>

    <div class="settings-section">
      <h2>Delete Account</h2>
      <p>Permanently delete your account and all associated data. This action cannot be undone.</p>
      <button class="delete-button">Delete Account</button>
    </div>
  </div>
  <script>
    (function() {
      // Export button functionality
      var exportBtn = document.querySelector('.export-button');
      if (exportBtn) {
        exportBtn.addEventListener('click', function(e) {
          e.preventDefault();
          // In a real implementation, this would trigger an export
          // For testing, we just show a message
          alert('Export request sent! You will receive an email with your data.');
        });
      }
    })();
  </script>
</body>
</html>`;
}

function startMockServer(port = 0): Promise<MockServer> {
  const server = http.createServer((req: IncomingMessage, res: ServerResponse) => {
    const url = req.url || '/';
    // Data Controls settings page
    if (url.startsWith('/settings/DataControls')) {
      const config = parseDataControlsConfig(url);
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(dataControlsPageHtml(config));
      return;
    }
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
    const adapter = new ChatGptAdapter();
    expect(adapter.serviceId).toBe('chatgpt');
  });

  test('has correct displayName', () => {
    const adapter = new ChatGptAdapter();
    expect(adapter.displayName).toBe('ChatGPT');
  });

  test('has correct primaryUrl', () => {
    const adapter = new ChatGptAdapter();
    expect(adapter.primaryUrl).toBe('https://chatgpt.com');
  });

  test('supports expected features', () => {
    const adapter = new ChatGptAdapter();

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
    const adapter = new ChatGptAdapter();
    const features = adapter.supportedFeatures();

    expect(features.has(ChatFeature.WebSearch)).toBe(true);
    expect(features.has(ChatFeature.FileUpload)).toBe(true);
    expect(features.has(ChatFeature.ModelSelection)).toBe(true);
    expect(features.size).toBe(7);
  });

  test('availableModels returns expected models', () => {
    const adapter = new ChatGptAdapter();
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
    const adapter = new ChatGptAdapter();
    const selector = adapter.inputSelector();

    expect(selector.primary).toBe('[data-testid="prompt-textarea"]');
    expect(selector.fallbacks.length).toBeGreaterThan(0);
  });

  test('submitSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter();
    const selector = adapter.submitSelector();

    expect(selector.primary).toBe('[data-testid="send-button"]');
    expect(selector.fallbacks.length).toBeGreaterThan(0);
  });

  test('stopSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter();
    const selector = adapter.stopSelector();

    expect(selector).not.toBeNull();
    expect(selector!.primary).toBe('[data-testid="stop-button"]');
  });

  test('responseContainerSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter();
    const selector = adapter.responseContainerSelector();

    expect(selector.primary).toBe('[data-message-author-role="assistant"]');
  });

  test('sidebarSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter();
    const selector = adapter.sidebarSelector();

    expect(selector.primary).toBe('nav[aria-label="Chat history"]');
  });

  test('newChatSelector returns valid selector', () => {
    const adapter = new ChatGptAdapter();
    const selector = adapter.newChatSelector();

    expect(selector.primary).toBe('[data-testid="new-chat-button"]');
  });
});

test.describe('ChatGptAdapter - verifyLogin with mock Frame', () => {
  test('returns authenticated when profile button is present', async () => {
    const mockElement = createMockElement('profile-btn', 'TestUser');
    const mockFrame = createMockFrame(new Map([[`[data-testid="profile-button"]`, mockElement]]));

    const adapter = new ChatGptAdapter();
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('authenticated');
  });

  test('returns authenticated when user avatar is present', async () => {
    const mockElement = createMockElement('avatar');
    const mockFrame = createMockFrame(new Map([[`img[alt*="User"]`, mockElement]]));

    const adapter = new ChatGptAdapter();
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('authenticated');
  });

  test('returns not_authenticated when login button is present', async () => {
    const mockElement = createMockElement('login-btn');
    const mockFrame = createMockFrame(new Map([[`[data-testid="login-button"]`, mockElement]]));

    const adapter = new ChatGptAdapter();
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('not_authenticated');
  });

  test('returns not_authenticated when sign up button is present', async () => {
    const mockElement = createMockElement('signup-btn');
    const mockFrame = createMockFrame(new Map([[`button:has-text("Sign up")`, mockElement]]));

    const adapter = new ChatGptAdapter();
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('not_authenticated');
  });

  test('returns unknown when no indicators are present', async () => {
    const mockFrame = createMockFrame(new Map());

    const adapter = new ChatGptAdapter();
    const status = await adapter.verifyLogin(mockFrame);

    expect(status.status).toBe('unknown');
  });
});

test.describe('ChatGptAdapter - Implemented Methods with Mock Frame', () => {
  // Note: submitPrompt, isStreaming, and stopGeneration are now implemented
  // Tests with real browser are in the dedicated test describe blocks below

  test('isStreaming returns false when stop button not found', async () => {
    const adapter = new ChatGptAdapter();
    // Mock frame with no stop button
    const mockFrame = createMockFrame(new Map());

    const streaming = await adapter.isStreaming(mockFrame);
    expect(streaming).toBe(false);
  });

  test('stopGeneration does nothing when stop button not found', async () => {
    const adapter = new ChatGptAdapter();
    // Mock frame with no stop button
    const mockFrame = createMockFrame(new Map());

    // Should not throw
    await expect(adapter.stopGeneration(mockFrame)).resolves.not.toThrow();
  });

  // Note: newChat is implemented and tested in the dedicated test describe block
  // Note: submitPrompt, isStreaming, stopGeneration are tested with mock server below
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

    const adapter = new ChatGptAdapter();
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('authenticated');
    if (status.status === 'authenticated') {
      expect(status.username).toBe('TestUser');
    }
  });

  test('returns authenticated with custom username', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&username=JaneDoe`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('authenticated');
    if (status.status === 'authenticated') {
      expect(status.username).toBe('JaneDoe');
    }
  });

  test('returns not_authenticated when logged_in=false on main page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('not_authenticated');
  });

  test('returns authenticated when logged_in=true on settings page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt/settings?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const status = await adapter.verifyLogin(page.mainFrame());

    expect(status.status).toBe('authenticated');
  });

  test('returns not_authenticated when logged_in=false on settings page', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt/settings?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();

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

    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();

    // Request only 2 chats with limit
    const chats = await adapter.listChats(page.mainFrame(), { limit: 2 });

    expect(chats).toHaveLength(2);
    expect(chats[0].id).toBe('chat-uuid-1');
    expect(chats[1].id).toBe('chat-uuid-2');
  });

  test('limit of 0 returns empty array', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const chats = await adapter.listChats(page.mainFrame(), { limit: 0 });

    expect(chats).toHaveLength(0);
  });

  test('handles empty chat history (no chats) returns empty array', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=0`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const chats = await adapter.listChats(page.mainFrame());

    expect(chats).toHaveLength(0);
  });

  test('returns empty array when logged out (sidebar hidden)', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const chats = await adapter.listChats(page.mainFrame());

    // When logged out, the sidebar is not rendered, so no chat items are found
    expect(chats).toHaveLength(0);
  });

  test('limit larger than available chats returns all available', async () => {
    await page.goto(`http://localhost:${mockServer.port}/chatgpt?logged_in=true&chats=2`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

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

    const adapter = new ChatGptAdapter();
    const messages = await adapter.enumerateMessages(page.mainFrame());

    // 3 message pairs = 6 messages total (3 user + 3 assistant)
    expect(messages).toHaveLength(6);
  });

  test('messages have correct roles', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/test-chat-1?messages=2`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();
    const messages = await adapter.enumerateMessages(page.mainFrame());

    for (const msg of messages) {
      expect(msg.content).toBeTruthy();
      expect(msg.content.length).toBeGreaterThan(0);
    }
  });

  test('messages have correct content', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/test-chat-1?messages=1`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const messages = await adapter.enumerateMessages(page.mainFrame());

    // Verify specific content from our mock
    expect(messages[0].content).toContain('User message 1');
    expect(messages[1].content).toContain('Assistant response 1');
  });

  test('extracts message IDs when available', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/test-chat-1?messages=1`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const messages = await adapter.enumerateMessages(page.mainFrame());

    // Our mock generates data-message-id attributes
    expect(messages[0].id).toBe('user-msg-1');
    expect(messages[1].id).toBe('assistant-msg-1');
  });

  test('returns empty array when no messages present', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/empty-chat?messages=0`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const messages = await adapter.enumerateMessages(page.mainFrame());

    expect(messages).toHaveLength(0);
  });

  test('handles many messages correctly', async () => {
    await page.goto(`http://localhost:${mockServer.port}/c/long-chat?messages=10`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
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
    const adapter = new ChatGptAdapter();
    await adapter.loadChat(page.mainFrame(), 'my-test-chat');

    // Verify we navigated to the chat URL
    expect(page.url()).toContain('/c/my-test-chat');
  });

  test('returns ChatSession with correct chat ID', async () => {
    const adapter = new ChatGptAdapter();
    const session = await adapter.loadChat(page.mainFrame(), 'test-chat-123');

    expect(session.id).toBe('test-chat-123');
    expect(session.serviceId).toBe('chatgpt');
  });

  test('returns ChatSession with messages loaded', async () => {
    const adapter = new ChatGptAdapter();
    // The chat page at /c/{id} will have messages based on query param (default 2 pairs)
    const session = await adapter.loadChat(page.mainFrame(), 'chat-with-messages');

    const messages = session.messages();
    // Default is 2 message pairs = 4 messages
    expect(messages.length).toBeGreaterThanOrEqual(4);
  });

  test('messages in session have correct roles', async () => {
    const adapter = new ChatGptAdapter();
    const session = await adapter.loadChat(page.mainFrame(), 'chat-roles-test');

    const messages = session.messages();
    const roles = messages.map(m => m.role);

    expect(roles).toContain(MessageRole.User);
    expect(roles).toContain(MessageRole.Assistant);
  });

  test('session URL reflects loaded chat', async () => {
    const adapter = new ChatGptAdapter();
    const session = await adapter.loadChat(page.mainFrame(), 'url-test-chat');

    expect(session.url).toContain('/c/url-test-chat');
  });

  test('handles chat with no messages', async () => {
    // Navigate to a chat URL with messages=0 first
    await page.goto(`${baseUrl}/c/empty?messages=0`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    // Navigate to a new empty chat
    const session = await adapter.loadChat(page.mainFrame(), 'new-empty-chat');

    // The loadChat will navigate to /c/new-empty-chat which defaults to 2 message pairs
    // This tests that the session is created even with the default messages
    expect(session.id).toBe('new-empty-chat');
    expect(session.serviceId).toBe('chatgpt');
  });

  test('session messages method returns copy of messages', async () => {
    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // After newChat, messages should be cleared
    const messagesAfter = await page.$$('[data-message-author-role]');
    expect(messagesAfter.length).toBe(0);
  });

  test('returns ChatSession with no messages', async () => {
    // Navigate to a chat page with messages
    await page.goto(`${baseUrl}/c/existing-chat?messages=3`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const session = await adapter.newChat(page.mainFrame());

    // The session should have no messages since it's a new chat
    const messages = session.messages();
    expect(messages).toHaveLength(0);
  });

  test('returns ChatSession with correct serviceId', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const session = await adapter.newChat(page.mainFrame());

    expect(session.serviceId).toBe('chatgpt');
  });

  test('returns ChatSession with null title for new chat', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const session = await adapter.newChat(page.mainFrame());

    // New chats don't have a title yet
    expect(session.title).toBeNull();
  });

  test('input field is available after newChat', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();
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

    const adapter = new ChatGptAdapter();
    const session = await adapter.newChat(page.mainFrame());

    expect(session).toBeDefined();
    expect(session.id).toBeTruthy();
    expect(session.messages()).toHaveLength(0);
  });
});

test.describe('ChatGptAdapter - submit wait thresholds', () => {
  test('regular submitPrompt wait thresholds use the full configured timeout', () => {
    const thresholds = (ChatGptAdapter as typeof ChatGptAdapter & {
      responseWaitThresholds: (
        timeoutMs: number,
        deepResearch?: boolean,
      ) => {
        stabilityThresholdMs: number;
        statusStabilityThresholdMs: number;
        maxWaitForResponseMs: number;
      };
    }).responseWaitThresholds(120000, false);

    expect(thresholds.stabilityThresholdMs).toBe(2000);
    expect(thresholds.statusStabilityThresholdMs).toBe(120000);
    expect(thresholds.maxWaitForResponseMs).toBe(120000);
  });
});

test.describe('ChatGptAdapter - submitPrompt', () => {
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

  test('submitPrompt yields started event', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'Hello, test!')) {
      events.push(event);
    }

    // Check that we received a 'started' event
    const startedEvents = events.filter(e => e.event === 'started');
    expect(startedEvents.length).toBe(1);
    expect(startedEvents[0].event).toBe('started');
  });

  test('submitPrompt yields text_delta event', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'Hello, test!')) {
      events.push(event);
    }

    // Check that we received at least one 'text_delta' event with content
    // With streaming observation, we may get multiple text_delta events
    const textDeltaEvents = events.filter(e => e.event === 'text_delta');
    expect(textDeltaEvents.length).toBeGreaterThanOrEqual(1);
    if (textDeltaEvents[0].event === 'text_delta') {
      expect(textDeltaEvents[0].content).toBeTruthy();
      expect(textDeltaEvents[0].content.length).toBeGreaterThan(0);
    }
  });

  test('submitPrompt ignores transient status chrome and waits for final content', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'status placeholder test', {
      timeout: 8000,
    })) {
      events.push(event);
    }

    const content = events
      .filter((event): event is import('../types.js').TextDeltaEvent => event.event === 'text_delta')
      .map(event => event.content)
      .join('');

    expect(content).toContain('Technical Approach');
    expect(content).toContain('Verification Plan');
    expect(content).not.toContain('Producing the brief');
    expect(content).not.toContain('Stop research');
  });

  test('submitPrompt yields failed when only transient status appears before timeout', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'status only timeout test', {
      timeout: 800,
    })) {
      events.push(event);
    }

    const failedEvents = events.filter(
      (event): event is import('../types.js').StreamFailedEvent => event.event === 'failed',
    );
    expect(failedEvents).toHaveLength(1);
    expect(failedEvents[0].recoverable).toBe(true);
    expect(failedEvents[0].errorCode).toBe('EmptyResponse');
    expect(failedEvents[0].error).toContain('No meaningful response captured before timeout');
    expect(events.some(event => event.event === 'completed')).toBe(false);
  });

  test('submitPrompt yields completed event', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'Hello, test!')) {
      events.push(event);
    }

    // Check that we received a 'completed' event
    const completedEvents = events.filter(e => e.event === 'completed');
    expect(completedEvents.length).toBe(1);
    expect(completedEvents[0].event).toBe('completed');
    if (completedEvents[0].event === 'completed') {
      expect(completedEvents[0].durationMs).toBeGreaterThanOrEqual(0);
    }
  });

  test('submitPrompt events are in correct order', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'Test prompt')) {
      events.push(event);
    }

    // Events should be in order: started, text_delta(s), completed
    // With streaming observation, we may get multiple text_delta events
    expect(events.length).toBeGreaterThanOrEqual(3);
    expect(events[0].event).toBe('started');
    expect(events[events.length - 1].event).toBe('completed');
    // All middle events should be text_delta
    for (let i = 1; i < events.length - 1; i++) {
      expect(events[i].event).toBe('text_delta');
    }
  });

  test('submitPrompt adds user message to DOM', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // Submit a prompt
    // eslint-disable-next-line @typescript-eslint/no-unused-vars
    for await (const _event of adapter.submitPrompt(page.mainFrame(), 'User test message')) {
      // Consume all events
    }

    // Check that user message was added to DOM
    const userMessages = await page.$$('[data-message-author-role="user"]');
    expect(userMessages.length).toBeGreaterThan(0);

    const lastUserMessage = userMessages[userMessages.length - 1];
    const text = await lastUserMessage.textContent();
    expect(text).toContain('User test message');
  });

  test('submitPrompt adds assistant response to DOM', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // Submit a prompt
    // eslint-disable-next-line @typescript-eslint/no-unused-vars
    for await (const _event of adapter.submitPrompt(page.mainFrame(), 'Test prompt')) {
      // Consume all events
    }

    // Check that assistant message was added to DOM
    const assistantMessages = await page.$$('[data-message-author-role="assistant"]');
    expect(assistantMessages.length).toBeGreaterThan(0);
  });
});

test.describe('ChatGptAdapter - submitAndWait', () => {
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

  test('submitAndWait returns ChatResponse with content', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const response = await adapter.submitAndWait(page.mainFrame(), 'What is 2 + 2?');

    expect(response).toBeDefined();
    expect(response.content).toBeTruthy();
    expect(response.content.length).toBeGreaterThan(0);
  });

  test('submitAndWait response contains expected answer', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const response = await adapter.submitAndWait(page.mainFrame(), 'What is 2 + 2?');

    // Our mock server responds with "The answer is 4." for this type of prompt
    expect(response.content).toContain('4');
  });

  test('submitAndWait returns ChatResponse with durationMs', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const response = await adapter.submitAndWait(page.mainFrame(), 'Test prompt');

    expect(response.durationMs).toBeDefined();
    expect(response.durationMs).toBeGreaterThanOrEqual(0);
  });

  test('submitAndWait works from ChatSession', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const session = await adapter.newChat(page.mainFrame());

    // Use the session's submitAndWait method
    const response = await session.submitAndWait('What is 2 + 2?');

    expect(response).toBeDefined();
    expect(response.content).toBeTruthy();
    expect(response.content).toContain('4');
  });
});

test.describe('ChatGptAdapter - isStreaming', () => {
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

  test('isStreaming returns false when not streaming', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Before any prompt is submitted, should not be streaming
    const streaming = await adapter.isStreaming(page.mainFrame());
    expect(streaming).toBe(false);
  });

  test('isStreaming returns true during generation', async () => {
    // Use a longer response delay so we can check isStreaming during generation
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=500`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // Type the prompt and click send manually to control timing
    const input = await page.$('[data-testid="prompt-textarea"]');
    expect(input).not.toBeNull();
    await input!.fill('Test streaming prompt');

    const sendBtn = await page.$('[data-testid="send-button"]');
    expect(sendBtn).not.toBeNull();
    await sendBtn!.click();

    // Immediately check if streaming (stop button should be visible)
    // Wait a tiny bit to let the click handler run
    await page.waitForTimeout(50);

    const streaming = await adapter.isStreaming(page.mainFrame());
    expect(streaming).toBe(true);

    // Wait for streaming to complete
    await page.waitForTimeout(600);

    // Now should not be streaming
    const streamingAfter = await adapter.isStreaming(page.mainFrame());
    expect(streamingAfter).toBe(false);
  });

  test('isStreaming returns false after generation completes', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // Submit and wait for completion
    await adapter.submitAndWait(page.mainFrame(), 'Test prompt');

    // After completion, should not be streaming
    const streaming = await adapter.isStreaming(page.mainFrame());
    expect(streaming).toBe(false);
  });
});

test.describe('ChatGptAdapter - stopGeneration', () => {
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

  test('stopGeneration clicks stop button', async () => {
    // Use a longer response delay so we can test stop during generation
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=2000`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // Type the prompt and click send manually to start generation
    const input = await page.$('[data-testid="prompt-textarea"]');
    expect(input).not.toBeNull();
    await input!.fill('Test stop generation');

    const sendBtn = await page.$('[data-testid="send-button"]');
    expect(sendBtn).not.toBeNull();
    await sendBtn!.click();

    // Wait a tiny bit for streaming to start
    await page.waitForTimeout(50);

    // Verify streaming is happening
    const streamingBefore = await adapter.isStreaming(page.mainFrame());
    expect(streamingBefore).toBe(true);

    // Call stopGeneration
    await adapter.stopGeneration(page.mainFrame());

    // Verify streaming has stopped (stop button should be hidden)
    const streamingAfter = await adapter.isStreaming(page.mainFrame());
    expect(streamingAfter).toBe(false);
  });

  test('stopGeneration does nothing when not streaming', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Should not throw when calling stopGeneration when not streaming
    await expect(adapter.stopGeneration(page.mainFrame())).resolves.not.toThrow();
  });

  test('stopGeneration via ChatSession', async () => {
    // Use a longer response delay
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&response_delay=2000`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const session = await adapter.newChat(page.mainFrame());

    // Type the prompt and click send manually to start generation
    const input = await page.$('[data-testid="prompt-textarea"]');
    expect(input).not.toBeNull();
    await input!.fill('Test session stop');

    const sendBtn = await page.$('[data-testid="send-button"]');
    expect(sendBtn).not.toBeNull();
    await sendBtn!.click();

    // Wait for streaming to start
    await page.waitForTimeout(50);

    // Stop via session
    await session.stopGeneration();

    // Verify streaming has stopped
    const streaming = await session.isStreaming();
    expect(streaming).toBe(false);
  });
});

test.describe('ChatGptAdapter - Streaming Observation (M-ChatGPT-5)', () => {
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

  test('submitPrompt yields multiple text_delta events during streaming', async () => {
    // Use word streaming with a reasonable delay to observe multiple deltas
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&stream_words=true&word_delay=30`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'streaming test')) {
      events.push(event);
    }

    // Filter text_delta events
    const textDeltaEvents = events.filter(e => e.event === 'text_delta');

    // With word-by-word streaming, we should get multiple text_delta events
    // The test prompt "streaming test" should trigger a multi-word response
    // that gets streamed incrementally
    expect(textDeltaEvents.length).toBeGreaterThan(1);
  });

  test('text_delta events arrive during streaming, not all at end', async () => {
    // Use word streaming with delays
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&stream_words=true&word_delay=40`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // Track when each event is received
    const eventTimestamps: { event: string; timestamp: number }[] = [];
    const startTime = Date.now();

    for await (const event of adapter.submitPrompt(page.mainFrame(), 'streaming test')) {
      eventTimestamps.push({
        event: event.event,
        timestamp: Date.now() - startTime,
      });
    }

    // Get text_delta timestamps
    const textDeltaTimestamps = eventTimestamps
      .filter(e => e.event === 'text_delta')
      .map(e => e.timestamp);

    // Get the completed event timestamp
    const completedTimestamp = eventTimestamps.find(e => e.event === 'completed')?.timestamp ?? 0;

    // If we have multiple text_delta events, they should be spread over time
    // not all bunched up at the end
    if (textDeltaTimestamps.length > 1) {
      // Calculate the time span of text_delta events
      const firstDelta = Math.min(...textDeltaTimestamps);
      const lastDelta = Math.max(...textDeltaTimestamps);
      const deltaSpan = lastDelta - firstDelta;

      // The text_delta events should span at least some meaningful time
      // (not all at once)
      expect(deltaSpan).toBeGreaterThan(0);

      // The last text_delta should not be the same moment as completed
      // (it should arrive before completion)
      expect(lastDelta).toBeLessThanOrEqual(completedTimestamp);
    }
  });

  test('concatenating text_deltas produces the full response', async () => {
    // Use word streaming
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&stream_words=true&word_delay=25`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'streaming test')) {
      events.push(event);
    }

    // Concatenate all text_delta content
    const textDeltaContent = events
      .filter((e): e is import('../types.js').TextDeltaEvent => e.event === 'text_delta')
      .map(e => e.content)
      .join('');

    // Get the full response from the DOM after streaming completes
    const assistantMessages = await page.$$('[data-message-author-role="assistant"]');
    expect(assistantMessages.length).toBeGreaterThan(0);

    const lastAssistantMsg = assistantMessages[assistantMessages.length - 1];
    const fullDomContent = (await lastAssistantMsg.textContent())?.trim() ?? '';

    // The concatenated deltas should match the full response
    // (allowing for whitespace normalization)
    expect(textDeltaContent.trim()).toBe(fullDomContent);
  });

  test('submitPrompt still works with non-streaming mode (stream_words=false)', async () => {
    // Use the legacy non-streaming mode
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&stream_words=false&response_delay=50`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'Hello, test!')) {
      events.push(event);
    }

    // In non-streaming mode, we should still get the basic events
    expect(events.some(e => e.event === 'started')).toBe(true);
    expect(events.some(e => e.event === 'completed')).toBe(true);

    // Should have at least one text_delta with content
    const textDeltaEvents = events.filter(
      (e): e is import('../types.js').TextDeltaEvent => e.event === 'text_delta',
    );
    expect(textDeltaEvents.length).toBeGreaterThanOrEqual(1);

    // Total content should not be empty
    const totalContent = textDeltaEvents.map(e => e.content).join('');
    expect(totalContent.length).toBeGreaterThan(0);
  });

  test('streaming observation handles rapid updates', async () => {
    // Use very fast word streaming to stress test
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&stream_words=true&word_delay=10`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'streaming test')) {
      events.push(event);
    }

    // Should complete without errors
    expect(events.some(e => e.event === 'started')).toBe(true);
    expect(events.some(e => e.event === 'completed')).toBe(true);

    // Concatenated content should be valid
    const content = events
      .filter((e): e is import('../types.js').TextDeltaEvent => e.event === 'text_delta')
      .map(e => e.content)
      .join('');

    expect(content.length).toBeGreaterThan(0);
  });

  test('submitAndWait collects all streaming deltas into final response', async () => {
    // Use word streaming
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&stream_words=true&word_delay=25`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // Use submitAndWait which should collect all text_delta events
    const response = await adapter.submitAndWait(page.mainFrame(), 'streaming test');

    // The response should have content
    expect(response.content).toBeTruthy();
    expect(response.content.length).toBeGreaterThan(0);

    // The content should match what's in the DOM
    const assistantMessages = await page.$$('[data-message-author-role="assistant"]');
    expect(assistantMessages.length).toBeGreaterThan(0);

    const lastAssistantMsg = assistantMessages[assistantMessages.length - 1];
    const domContent = (await lastAssistantMsg.textContent())?.trim() ?? '';

    expect(response.content.trim()).toBe(domContent);
  });

  test('streaming events are properly ordered (started, deltas, completed)', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&stream_words=true&word_delay=30`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: import('../types.js').ChatStreamEvent[] = [];
    for await (const event of adapter.submitPrompt(page.mainFrame(), 'streaming test')) {
      events.push(event);
    }

    // First event should be 'started'
    expect(events[0].event).toBe('started');

    // Last event should be 'completed'
    expect(events[events.length - 1].event).toBe('completed');

    // All events between should be 'text_delta' (or other valid stream events)
    for (let i = 1; i < events.length - 1; i++) {
      expect(events[i].event).toBe('text_delta');
    }
  });
});

test.describe('ChatGptAdapter - Model Selection (M-ChatGPT-6)', () => {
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

  test('currentModel returns the current model ID from model selector button', async () => {
    // Navigate to page with default model (gpt-4o)
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const currentModel = await adapter.currentModel(page.mainFrame());

    expect(currentModel).toBe('gpt-4o');
  });

  test('currentModel returns null when not logged in (no model selector)', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const currentModel = await adapter.currentModel(page.mainFrame());

    expect(currentModel).toBeNull();
  });

  test('currentModel returns correct model when different model is set', async () => {
    // Navigate to page with gpt-4o-mini selected
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&model=gpt-4o-mini`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const currentModel = await adapter.currentModel(page.mainFrame());

    expect(currentModel).toBe('gpt-4o-mini');
  });

  test('availableModels returns correct models', () => {
    const adapter = new ChatGptAdapter();
    const models = adapter.availableModels();

    expect(models.length).toBe(4);
    expect(models.map(m => m.id)).toContain('gpt-4o');
    expect(models.map(m => m.id)).toContain('gpt-4o-mini');
    expect(models.map(m => m.id)).toContain('o1');
    expect(models.map(m => m.id)).toContain('o3');
  });

  test('selectModel opens dropdown and selects model', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&model=gpt-4o`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify starting model
    const initialModel = await adapter.currentModel(page.mainFrame());
    expect(initialModel).toBe('gpt-4o');

    // Select a different model
    await adapter.selectModel(page.mainFrame(), 'gpt-4o-mini');

    // Verify the model was changed
    const newModel = await adapter.currentModel(page.mainFrame());
    expect(newModel).toBe('gpt-4o-mini');
  });

  test('selectModel changes the current model', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&model=gpt-4o`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Select o1 model
    await adapter.selectModel(page.mainFrame(), 'o1');
    expect(await adapter.currentModel(page.mainFrame())).toBe('o1');

    // Select o3 model
    await adapter.selectModel(page.mainFrame(), 'o3');
    expect(await adapter.currentModel(page.mainFrame())).toBe('o3');

    // Select back to gpt-4o
    await adapter.selectModel(page.mainFrame(), 'gpt-4o');
    expect(await adapter.currentModel(page.mainFrame())).toBe('gpt-4o');
  });

  test('selectModel throws error for invalid model ID', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Attempt to select an invalid model
    await expect(adapter.selectModel(page.mainFrame(), 'invalid-model')).rejects.toThrow(
      /Invalid model ID/,
    );
  });

  test('selectModel throws error when model selector not found (not logged in)', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Attempt to select model when not logged in (no model selector)
    await expect(adapter.selectModel(page.mainFrame(), 'gpt-4o')).rejects.toThrow(
      /Model selector button/,
    );
  });

  test('model selector dropdown closes after selection', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.selectModel(page.mainFrame(), 'gpt-4o-mini');

    // Check that the dropdown is hidden after selection
    const dropdown = await page.$('.model-dropdown');
    if (dropdown) {
      const isVisible = await dropdown.isVisible();
      expect(isVisible).toBe(false);
    }
  });

  test('model selection persists (next prompt uses selected model)', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&model=gpt-4o`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // Select gpt-4o-mini model
    await adapter.selectModel(page.mainFrame(), 'gpt-4o-mini');

    // Verify model is still selected
    let currentModel = await adapter.currentModel(page.mainFrame());
    expect(currentModel).toBe('gpt-4o-mini');

    // Submit a prompt (model should remain the same)
    await adapter.submitAndWait(page.mainFrame(), 'Test prompt');

    // Model should still be gpt-4o-mini after submitting
    currentModel = await adapter.currentModel(page.mainFrame());
    expect(currentModel).toBe('gpt-4o-mini');
  });

  test('model selection works on chat page with messages', async () => {
    await page.goto(`${baseUrl}/c/test-chat?messages=2&model=gpt-4o`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initial model
    expect(await adapter.currentModel(page.mainFrame())).toBe('gpt-4o');

    // Select a different model
    await adapter.selectModel(page.mainFrame(), 'o1');

    // Verify model was changed
    expect(await adapter.currentModel(page.mainFrame())).toBe('o1');
  });

  test('model selector button has correct aria attributes', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const modelSelectorBtn = await page.$('[data-testid="model-switcher-dropdown-button"]');
    expect(modelSelectorBtn).not.toBeNull();

    // Check aria attributes
    const ariaLabel = await modelSelectorBtn!.getAttribute('aria-label');
    expect(ariaLabel).toBe('Select model');

    const ariaExpanded = await modelSelectorBtn!.getAttribute('aria-expanded');
    expect(ariaExpanded).toBe('false');

    const ariaHaspopup = await modelSelectorBtn!.getAttribute('aria-haspopup');
    expect(ariaHaspopup).toBe('listbox');
  });

  test('model dropdown opens when button is clicked', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    // Click the model selector button
    const modelSelectorBtn = await page.$('[data-testid="model-switcher-dropdown-button"]');
    expect(modelSelectorBtn).not.toBeNull();
    await modelSelectorBtn!.click();

    // Check that dropdown is visible
    const dropdown = await page.$('.model-dropdown');
    expect(dropdown).not.toBeNull();
    const isVisible = await dropdown!.isVisible();
    expect(isVisible).toBe(true);

    // Check that all model options are present
    const options = await page.$$('.model-option');
    expect(options.length).toBe(4);
  });

  test('model dropdown closes when Escape key is pressed', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    // Open the dropdown
    const modelSelectorBtn = await page.$('[data-testid="model-switcher-dropdown-button"]');
    await modelSelectorBtn!.click();

    // Verify dropdown is open
    let dropdown = await page.$('.model-dropdown');
    expect(await dropdown!.isVisible()).toBe(true);

    // Press Escape
    await page.keyboard.press('Escape');

    // Verify dropdown is closed
    dropdown = await page.$('.model-dropdown');
    expect(await dropdown!.isVisible()).toBe(false);
  });
});

test.describe('ChatGptAdapter - Web Search Toggle (M-ChatGPT-7)', () => {
  let mockServer: MockServer;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;
  let baseUrl: string;

  test.beforeAll(async () => {
    mockServer = await startMockServer(0);
    baseUrl = `http://localhost:${mockServer.port}`;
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

  test('isWebSearchEnabled returns false when web search is disabled (default)', async () => {
    // Navigate to page with default settings (web_search=false)
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const isEnabled = await adapter.isWebSearchEnabled(page.mainFrame());

    expect(isEnabled).toBe(false);
  });

  test('isWebSearchEnabled returns true when web search is enabled', async () => {
    // Navigate to page with web_search=true
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const isEnabled = await adapter.isWebSearchEnabled(page.mainFrame());

    expect(isEnabled).toBe(true);
  });

  test('isWebSearchEnabled returns false when not logged in (no toggle)', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const isEnabled = await adapter.isWebSearchEnabled(page.mainFrame());

    expect(isEnabled).toBe(false);
  });

  test('setWebSearch(true) enables web search', async () => {
    // Start with web search disabled
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initial state is disabled
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(false);

    // Enable web search
    await adapter.setWebSearch(page.mainFrame(), true);

    // Verify web search is now enabled
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(true);
  });

  test('setWebSearch(false) disables web search', async () => {
    // Start with web search enabled
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initial state is enabled
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(true);

    // Disable web search
    await adapter.setWebSearch(page.mainFrame(), false);

    // Verify web search is now disabled
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(false);
  });

  test('setWebSearch does not toggle if already in desired state (enabled)', async () => {
    // Start with web search enabled
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initial state is enabled
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(true);

    // Call setWebSearch(true) when already enabled - should not change
    await adapter.setWebSearch(page.mainFrame(), true);

    // Verify still enabled
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(true);
  });

  test('setWebSearch does not toggle if already in desired state (disabled)', async () => {
    // Start with web search disabled
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initial state is disabled
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(false);

    // Call setWebSearch(false) when already disabled - should not change
    await adapter.setWebSearch(page.mainFrame(), false);

    // Verify still disabled
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(false);
  });

  test('setWebSearch throws error when not logged in (no toggle button)', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Should throw because search toggle button is not present
    await expect(adapter.setWebSearch(page.mainFrame(), true)).rejects.toThrow(
      /Search toggle button/,
    );
  });

  test('web search toggle state persists for subsequent prompts', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // Enable web search
    await adapter.setWebSearch(page.mainFrame(), true);
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(true);

    // Submit a prompt (state should persist)
    await adapter.submitAndWait(page.mainFrame(), 'Test prompt');

    // Web search should still be enabled after submitting
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(true);
  });

  test('aria-pressed attribute is correctly set to true when enabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=true`);
    await page.waitForLoadState('domcontentloaded');

    const searchToggle = await page.$('button:has-text("Search")');
    expect(searchToggle).not.toBeNull();

    const ariaPressed = await searchToggle!.getAttribute('aria-pressed');
    expect(ariaPressed).toBe('true');
  });

  test('aria-pressed attribute is correctly set to false when disabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=false`);
    await page.waitForLoadState('domcontentloaded');

    const searchToggle = await page.$('button:has-text("Search")');
    expect(searchToggle).not.toBeNull();

    const ariaPressed = await searchToggle!.getAttribute('aria-pressed');
    expect(ariaPressed).toBe('false');
  });

  test('clicking search toggle updates aria-pressed attribute', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=false`);
    await page.waitForLoadState('domcontentloaded');

    const searchToggle = await page.$('button:has-text("Search")');
    expect(searchToggle).not.toBeNull();

    // Initial state
    expect(await searchToggle!.getAttribute('aria-pressed')).toBe('false');

    // Click to enable
    await searchToggle!.click();
    expect(await searchToggle!.getAttribute('aria-pressed')).toBe('true');

    // Click to disable
    await searchToggle!.click();
    expect(await searchToggle!.getAttribute('aria-pressed')).toBe('false');
  });

  test('search toggle has active class when enabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=true`);
    await page.waitForLoadState('domcontentloaded');

    const searchToggle = await page.$('button:has-text("Search")');
    expect(searchToggle).not.toBeNull();

    const classList = await searchToggle!.evaluate(el => Array.from(el.classList));
    expect(classList).toContain('active');
  });

  test('search toggle does not have active class when disabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&web_search=false`);
    await page.waitForLoadState('domcontentloaded');

    const searchToggle = await page.$('button:has-text("Search")');
    expect(searchToggle).not.toBeNull();

    const classList = await searchToggle!.evaluate(el => Array.from(el.classList));
    expect(classList).not.toContain('active');
  });

  test('web search toggle works on chat page with messages', async () => {
    await page.goto(`${baseUrl}/c/test-chat?messages=2&web_search=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initial state
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(false);

    // Enable web search
    await adapter.setWebSearch(page.mainFrame(), true);

    // Verify state changed
    expect(await adapter.isWebSearchEnabled(page.mainFrame())).toBe(true);
  });

  test('search toggle button has correct aria-label', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const searchToggle = await page.$('button:has-text("Search")');
    expect(searchToggle).not.toBeNull();

    const ariaLabel = await searchToggle!.getAttribute('aria-label');
    expect(ariaLabel).toBe('Toggle web search');
  });
});

// ============================================================================
// M-ChatGPT-8: Agent Mode Tests
// ============================================================================

test.describe('ChatGptAdapter - Agent Mode (M-ChatGPT-8)', () => {
  let mockServer: MockServer;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;
  let baseUrl: string;

  test.beforeAll(async () => {
    mockServer = await startMockServer(0);
    baseUrl = `http://localhost:${mockServer.port}`;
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

  test('isAgentModeEnabled returns false when agent toggle not found', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const enabled = await adapter.isAgentModeEnabled(page.mainFrame());

    expect(enabled).toBe(false);
  });

  test('isAgentModeEnabled returns false when agent mode is disabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&agent_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const enabled = await adapter.isAgentModeEnabled(page.mainFrame());

    expect(enabled).toBe(false);
  });

  test('isAgentModeEnabled returns true when agent mode is enabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&agent_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const enabled = await adapter.isAgentModeEnabled(page.mainFrame());

    expect(enabled).toBe(true);
  });

  test('setAgentMode enables agent mode when disabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&agent_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initially disabled
    expect(await adapter.isAgentModeEnabled(page.mainFrame())).toBe(false);

    // Enable agent mode
    await adapter.setAgentMode(page.mainFrame(), true);

    // Verify now enabled
    expect(await adapter.isAgentModeEnabled(page.mainFrame())).toBe(true);
  });

  test('setAgentMode disables agent mode when enabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&agent_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initially enabled
    expect(await adapter.isAgentModeEnabled(page.mainFrame())).toBe(true);

    // Disable agent mode
    await adapter.setAgentMode(page.mainFrame(), false);

    // Verify now disabled
    expect(await adapter.isAgentModeEnabled(page.mainFrame())).toBe(false);
  });

  test('setAgentMode does nothing when state matches requested state', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&agent_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initially enabled
    expect(await adapter.isAgentModeEnabled(page.mainFrame())).toBe(true);

    // Call setAgentMode(true) when already enabled - should not change
    await adapter.setAgentMode(page.mainFrame(), true);

    // Verify still enabled
    expect(await adapter.isAgentModeEnabled(page.mainFrame())).toBe(true);
  });

  test('setAgentMode throws error when not logged in (no toggle button)', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Should throw because agent toggle button is not present
    await expect(adapter.setAgentMode(page.mainFrame(), true)).rejects.toThrow(
      /Agent toggle button/,
    );
  });

  test('agent toggle button has correct aria-pressed attribute when enabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&agent_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const agentToggle = await page.$('button:has-text("Agent")');
    expect(agentToggle).not.toBeNull();

    const ariaPressed = await agentToggle!.getAttribute('aria-pressed');
    expect(ariaPressed).toBe('true');
  });

  test('agent toggle button has correct aria-pressed attribute when disabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&agent_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const agentToggle = await page.$('button:has-text("Agent")');
    expect(agentToggle).not.toBeNull();

    const ariaPressed = await agentToggle!.getAttribute('aria-pressed');
    expect(ariaPressed).toBe('false');
  });

  test('clicking agent toggle updates aria-pressed attribute', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&agent_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const agentToggle = await page.$('button:has-text("Agent")');
    expect(agentToggle).not.toBeNull();

    // Initial state
    expect(await agentToggle!.getAttribute('aria-pressed')).toBe('false');

    // Click to enable
    await agentToggle!.click();
    expect(await agentToggle!.getAttribute('aria-pressed')).toBe('true');

    // Click to disable
    await agentToggle!.click();
    expect(await agentToggle!.getAttribute('aria-pressed')).toBe('false');
  });

  test('agent toggle has active class when enabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&agent_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const agentToggle = await page.$('button:has-text("Agent")');
    expect(agentToggle).not.toBeNull();

    const classList = await agentToggle!.evaluate(el => Array.from(el.classList));
    expect(classList).toContain('active');
  });

  test('agent toggle does not have active class when disabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&agent_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const agentToggle = await page.$('button:has-text("Agent")');
    expect(agentToggle).not.toBeNull();

    const classList = await agentToggle!.evaluate(el => Array.from(el.classList));
    expect(classList).not.toContain('active');
  });

  test('agent mode toggle works on chat page with messages', async () => {
    await page.goto(`${baseUrl}/c/test-chat?messages=2&agent_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initial state
    expect(await adapter.isAgentModeEnabled(page.mainFrame())).toBe(false);

    // Enable agent mode
    await adapter.setAgentMode(page.mainFrame(), true);

    // Verify state changed
    expect(await adapter.isAgentModeEnabled(page.mainFrame())).toBe(true);
  });

  test('agent toggle button has correct aria-label', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const agentToggle = await page.$('button:has-text("Agent")');
    expect(agentToggle).not.toBeNull();

    const ariaLabel = await agentToggle!.getAttribute('aria-label');
    expect(ariaLabel).toBe('Toggle agent mode');
  });
});

// ============================================================================
// M-ChatGPT-9: Deep Research Mode Tests
// ============================================================================

test.describe('ChatGptAdapter - Deep Research Mode (M-ChatGPT-9)', () => {
  let mockServer: MockServer;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;
  let baseUrl: string;

  test.beforeAll(async () => {
    mockServer = await startMockServer(0);
    baseUrl = `http://localhost:${mockServer.port}`;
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

  test('isDeepResearchEnabled returns false when research toggle not found', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const enabled = await adapter.isDeepResearchEnabled(page.mainFrame());

    expect(enabled).toBe(false);
  });

  test('isDeepResearchEnabled returns false when research mode is disabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const enabled = await adapter.isDeepResearchEnabled(page.mainFrame());

    expect(enabled).toBe(false);
  });

  test('isDeepResearchEnabled returns true when research mode is enabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const enabled = await adapter.isDeepResearchEnabled(page.mainFrame());

    expect(enabled).toBe(true);
  });

  test('setDeepResearch enables research mode when disabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initially disabled
    expect(await adapter.isDeepResearchEnabled(page.mainFrame())).toBe(false);

    // Enable research mode
    await adapter.setDeepResearch(page.mainFrame(), true);

    // Verify now enabled
    expect(await adapter.isDeepResearchEnabled(page.mainFrame())).toBe(true);
  });

  test('setDeepResearch disables research mode when enabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initially enabled
    expect(await adapter.isDeepResearchEnabled(page.mainFrame())).toBe(true);

    // Disable research mode
    await adapter.setDeepResearch(page.mainFrame(), false);

    // Verify now disabled
    expect(await adapter.isDeepResearchEnabled(page.mainFrame())).toBe(false);
  });

  test('setDeepResearch does nothing when state matches requested state', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify initially enabled
    expect(await adapter.isDeepResearchEnabled(page.mainFrame())).toBe(true);

    // Call setDeepResearch(true) when already enabled - should not change
    await adapter.setDeepResearch(page.mainFrame(), true);

    // Verify still enabled
    expect(await adapter.isDeepResearchEnabled(page.mainFrame())).toBe(true);
  });

  test('setDeepResearch throws error when not logged in (no toggle button)', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Should throw because research toggle button is not present
    await expect(adapter.setDeepResearch(page.mainFrame(), true)).rejects.toThrow(
      /Research toggle button/,
    );
  });

  test('research toggle button has correct aria-pressed attribute when enabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const researchToggle = await page.$('button:has-text("Research")');
    expect(researchToggle).not.toBeNull();

    const ariaPressed = await researchToggle!.getAttribute('aria-pressed');
    expect(ariaPressed).toBe('true');
  });

  test('research toggle button has correct aria-pressed attribute when disabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const researchToggle = await page.$('button:has-text("Research")');
    expect(researchToggle).not.toBeNull();

    const ariaPressed = await researchToggle!.getAttribute('aria-pressed');
    expect(ariaPressed).toBe('false');
  });

  test('clicking research toggle updates aria-pressed attribute', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const researchToggle = await page.$('button:has-text("Research")');
    expect(researchToggle).not.toBeNull();

    // Initial state
    expect(await researchToggle!.getAttribute('aria-pressed')).toBe('false');

    // Click to enable
    await researchToggle!.click();
    expect(await researchToggle!.getAttribute('aria-pressed')).toBe('true');

    // Click to disable
    await researchToggle!.click();
    expect(await researchToggle!.getAttribute('aria-pressed')).toBe('false');
  });

  test('research toggle has active class when enabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=true`);
    await page.waitForLoadState('domcontentloaded');

    const researchToggle = await page.$('button:has-text("Research")');
    expect(researchToggle).not.toBeNull();

    const classList = await researchToggle!.evaluate(el => Array.from(el.classList));
    expect(classList).toContain('active');
  });

  test('research toggle does not have active class when disabled', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const researchToggle = await page.$('button:has-text("Research")');
    expect(researchToggle).not.toBeNull();

    const classList = await researchToggle!.evaluate(el => Array.from(el.classList));
    expect(classList).not.toContain('active');
  });

  test('research toggle button has correct aria-label', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const researchToggle = await page.$('button:has-text("Research")');
    expect(researchToggle).not.toBeNull();

    const ariaLabel = await researchToggle!.getAttribute('aria-label');
    expect(ariaLabel).toBe('Toggle deep research');
  });

  test('startDeepResearch yields research_plan_created event', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    const events: ChatStreamEvent[] = [];
    for await (const event of adapter.startDeepResearch(
      page.mainFrame(),
      'What are the latest developments in quantum computing?',
      { maxDurationMs: 30000 },
    )) {
      events.push(event);
      // Stop after getting the first few events to keep test fast
      if (events.length >= 3) break;
    }

    // Should have received a research_plan_created event
    const planEvent = events.find(e => e.event === 'research_plan_created');
    expect(planEvent).toBeDefined();
    if (planEvent && planEvent.event === 'research_plan_created') {
      expect(planEvent.steps).toBeDefined();
      expect(planEvent.steps.length).toBeGreaterThan(0);
    }
  });

  test('startDeepResearch enables research mode', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true&research_mode=false`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    await adapter.newChat(page.mainFrame());

    // Verify research mode is disabled initially
    expect(await adapter.isDeepResearchEnabled(page.mainFrame())).toBe(false);

    // Start deep research - this should enable research mode
    const events: ChatStreamEvent[] = [];
    for await (const event of adapter.startDeepResearch(page.mainFrame(), 'Test research query', {
      maxDurationMs: 30000,
    })) {
      events.push(event);
      if (events.length >= 1) break;
    }

    // Research mode should now be enabled
    expect(await adapter.isDeepResearchEnabled(page.mainFrame())).toBe(true);
  });
});

// ============================================================================
// M-ChatGPT-10: Chat Export Tests
// ============================================================================

test.describe('ChatGptAdapter - Chat Export (M-ChatGPT-10)', () => {
  let mockServer: MockServer;
  let browser: Browser;
  let context: BrowserContext;
  let page: Page;
  let baseUrl: string;

  test.beforeAll(async () => {
    mockServer = await startMockServer(0);
    baseUrl = `http://localhost:${mockServer.port}`;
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

  test('DataControls page renders export button', async () => {
    await page.goto(`${baseUrl}/settings/DataControls?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const exportButton = await page.$('button:has-text("Export")');
    expect(exportButton).not.toBeNull();
  });

  test('DataControls page has settings page indicator', async () => {
    await page.goto(`${baseUrl}/settings/DataControls?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const settingsPage = await page.$('[data-testid="settings-page"]');
    expect(settingsPage).not.toBeNull();
  });

  test('isExportAvailable returns true when export button exists', async () => {
    await page.goto(`${baseUrl}/settings/DataControls?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const available = await adapter.isExportAvailable(page.mainFrame());

    expect(available).toBe(true);
  });

  test('isExportAvailable returns false on non-settings page', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const available = await adapter.isExportAvailable(page.mainFrame());

    expect(available).toBe(false);
  });

  test('exportChat returns stub with export_available status', async () => {
    await page.goto(`${baseUrl}/settings/DataControls?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();
    const result = await adapter.exportChat(page.mainFrame(), 'test-chat-id', { type: 'json' });

    expect(result).toBeDefined();
    expect(result.format.type).toBe('json');
    expect(result.filename).toBe('chatgpt-export-stub.json');

    // Parse the content to verify it contains the expected status
    const content = JSON.parse(result.content as string);
    expect(content.status).toBe('export_available');
  });

  test('exportChat navigates to DataControls page if not already there', async () => {
    await page.goto(`${baseUrl}/chatgpt?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Verify we're not on the DataControls page initially
    expect(page.url()).not.toContain('/settings/DataControls');

    // exportChat should navigate to DataControls
    const result = await adapter.exportChat(page.mainFrame(), 'test-chat-id', { type: 'json' });

    expect(result).toBeDefined();
    expect(result.format.type).toBe('json');
  });

  test('DataControls page has delete account button', async () => {
    await page.goto(`${baseUrl}/settings/DataControls?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const deleteButton = await page.$('button:has-text("Delete Account")');
    expect(deleteButton).not.toBeNull();
  });

  test('DataControls page shows correct heading', async () => {
    await page.goto(`${baseUrl}/settings/DataControls?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const heading = await page.$('h1');
    expect(heading).not.toBeNull();

    const headingText = await heading!.textContent();
    expect(headingText).toBe('Data Controls');
  });

  test('DataControls page has export section with description', async () => {
    await page.goto(`${baseUrl}/settings/DataControls?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const exportSection = await page.$('.settings-section:has(h2:text("Export Data"))');
    expect(exportSection).not.toBeNull();

    // Verify the section has descriptive text
    const description = await exportSection!.$('p');
    expect(description).not.toBeNull();
    const descText = await description!.textContent();
    expect(descText).toContain('email');
  });

  test('exportChat does not actually click the export button', async () => {
    await page.goto(`${baseUrl}/settings/DataControls?logged_in=true`);
    await page.waitForLoadState('domcontentloaded');

    const adapter = new ChatGptAdapter();

    // Set up a flag to detect if alert was triggered
    let alertTriggered = false;
    page.on('dialog', async dialog => {
      alertTriggered = true;
      await dialog.dismiss();
    });

    // Call exportChat - it should NOT click the button
    await adapter.exportChat(page.mainFrame(), 'test-chat-id', { type: 'json' });

    // Give some time for any alert to trigger
    await page.waitForTimeout(100);

    // Alert should NOT have been triggered since we don't click
    expect(alertTriggered).toBe(false);
  });
});

// ============================================================================
// Integration Tests for Plus/Pro Features
// Note: These tests document the expected behavior but are marked as skip
// since they require actual Plus/Pro subscription
// ============================================================================

test.describe('ChatGptAdapter - Plus/Pro Feature Integration (skipped)', () => {
  test.skip('Agent Mode with actual ChatGPT (requires Plus/Pro)', async () => {
    // This test would verify Agent Mode works with actual ChatGPT
    // It is skipped because it requires a Plus/Pro subscription
    // To run this test manually:
    // 1. Ensure you have a Plus/Pro subscription
    // 2. Run with the ChatGPT profile logged in
    // 3. Remove the test.skip annotation
  });

  test.skip('Deep Research with actual ChatGPT (requires Plus/Pro)', async () => {
    // This test would verify Deep Research works with actual ChatGPT
    // It is skipped because it requires a Plus/Pro subscription
    // Deep Research can take several minutes to complete
  });

  test.skip('Chat Export with actual ChatGPT', async () => {
    // This test would verify Chat Export works with actual ChatGPT
    // It is skipped because it would send actual emails
    // The export feature sends an email to the user's registered email
  });
});
