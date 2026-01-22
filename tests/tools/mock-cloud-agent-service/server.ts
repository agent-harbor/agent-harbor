/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Simple mock provider site for deterministic Playwright tests.
// Serves minimal pages for Codex/Copilot/Cursor/Jules flows.
import http, { IncomingMessage, ServerResponse } from 'http';
import { AddressInfo } from 'net';
import { URL } from 'url';

export interface MockServer {
  server: http.Server;
  port: number;
  close: () => Promise<void>;
}

/**
 * Configuration parameters for chat page behavior, parsed from query string.
 */
interface ChatConfig {
  /** Delay between words during streaming simulation (ms). Default: 50 */
  delay: number;
  /** Whether to simulate an error response. Default: false */
  fail: boolean;
  /** Total response timeout (ms). Default: 30000 */
  timeout: number;
}

/**
 * Configuration parameters for ChatGPT mock page, parsed from query string.
 */
interface ChatGptConfig {
  /** Whether the user is logged in. Default: true */
  loggedIn: boolean;
  /** Username to display when logged in. Default: 'TestUser' */
  username: string;
  /** Number of mock chat items to display in sidebar. Default: 2 */
  chats: number;
}

/**
 * Configuration parameters for ChatGPT chat page with messages.
 */
interface ChatGptChatPageConfig {
  /** The chat ID from the URL path */
  chatId: string;
  /** Number of message pairs (user + assistant) to display. Default: 2 */
  messages: number;
  /** Whether the user is logged in. Default: true */
  loggedIn: boolean;
  /** Username to display when logged in. Default: 'TestUser' */
  username: string;
}

/**
 * Parse ChatGPT configuration from URL query parameters.
 *
 * Supported parameters:
 * - logged_in: Whether user is logged in (default: true)
 * - username: Username to display when logged in (default: 'TestUser')
 * - chats: Number of mock chat items in sidebar (default: 2)
 *
 * @param urlString - The URL string with query parameters
 * @returns Parsed ChatGPT configuration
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
 * Parse ChatGPT chat page configuration from URL path and query parameters.
 *
 * Supported parameters:
 * - messages: Number of message pairs to display (default: 2)
 * - logged_in: Whether user is logged in (default: true)
 * - username: Username to display when logged in (default: 'TestUser')
 *
 * @param urlString - The URL string with path and query parameters
 * @returns Parsed ChatGPT chat page configuration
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

export function startMockServer(port = 0): Promise<MockServer> {
  const server = http.createServer((req: IncomingMessage, res: ServerResponse) => {
    const url = req.url || '/';
    if (url.startsWith('/codex')) {
      return html(res, codexPage('Codex'));
    }
    if (url.startsWith('/copilot')) {
      return html(res, copilotPage('Copilot'));
    }
    if (url.startsWith('/cursor')) {
      return html(res, cursorPage('Cursor'));
    }
    if (url.startsWith('/jules')) {
      return html(res, julesPage('Jules'));
    }
    if (url.startsWith('/chatgpt/settings')) {
      const config = parseChatGptConfig(url);
      return html(res, chatGptSettingsPage(config));
    }
    // Chat page with messages: /c/{chatId} - must be checked before /chatgpt
    if (url.match(/^\/c\/[^/?#]+/)) {
      const config = parseChatGptChatPageConfig(url);
      return html(res, chatGptChatPage(config));
    }
    if (url.startsWith('/chatgpt')) {
      const config = parseChatGptConfig(url);
      return html(res, chatGptPage(config));
    }
    if (url.startsWith('/chat')) {
      const config = parseChatConfig(url);
      return html(res, chatPage('Mock Chat', config));
    }
    html(res, landingPage());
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

function html(res: ServerResponse, body: string) {
  res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
  res.end(body);
}

function landingPage(): string {
  return `
<!doctype html>
<html><body>
  <h1>Mock Provider Site</h1>
  <ul>
    <li><a href="/codex">Codex</a></li>
    <li><a href="/copilot">Copilot</a></li>
    <li><a href="/cursor">Cursor</a></li>
    <li><a href="/jules">Jules</a></li>
    <li><a href="/chat">Chat (Generic)</a></li>
    <li><a href="/chatgpt">ChatGPT (Logged In)</a></li>
    <li><a href="/chatgpt?logged_in=false">ChatGPT (Logged Out)</a></li>
    <li><a href="/chatgpt/settings">ChatGPT Settings</a></li>
    <li><a href="/c/test-chat-id?messages=3">ChatGPT Chat Page (3 messages)</a></li>
  </ul>
</body></html>`;
}

/**
 * Parse chat configuration from URL query parameters.
 *
 * Supported parameters:
 * - delay: Delay between words in ms (default: 50)
 * - fail: Simulate error response (default: false)
 * - timeout: Total response time limit in ms (default: 30000)
 *
 * @param urlString - The URL string with query parameters
 * @returns Parsed chat configuration
 */
function parseChatConfig(urlString: string): ChatConfig {
  // Handle both absolute and relative URLs
  const url = new URL(urlString, 'http://localhost');
  const params = url.searchParams;

  return {
    delay: parseInt(params.get('delay') ?? '50', 10),
    fail: params.get('fail') === 'true',
    timeout: parseInt(params.get('timeout') ?? '30000', 10),
  };
}

/**
 * Generate the mock chat page HTML.
 *
 * This page provides a generic chat interface compatible with the ChatInterface trait,
 * with the following selectors:
 * - Input: [data-testid="prompt-textarea"]
 * - Submit: [data-testid="send-button"]
 * - Stop: [data-testid="stop-button"]
 * - Response container: [data-testid="response-container"]
 * - Messages: [data-message-author-role="user"] and [data-message-author-role="assistant"]
 *
 * The streaming simulation:
 * 1. Shows user message immediately
 * 2. Shows stop button
 * 3. Creates assistant message container
 * 4. Adds words one by one with configurable delay
 * 5. Hides stop button when done
 * 6. Includes "Echo: " prefix and the original prompt in the response
 *
 * @param title - Page title
 * @param config - Chat configuration from query params
 * @returns HTML string
 */
function chatPage(title: string, config: ChatConfig): string {
  // Encode config values into the page for JavaScript access
  const configJson = JSON.stringify(config);

  return `
<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <title>${title}</title>
  <style>
    * { box-sizing: border-box; }
    body {
      font-family: system-ui, -apple-system, sans-serif;
      margin: 0;
      padding: 20px;
      background: #f5f5f5;
    }
    h1 { margin-top: 0; }
    #chat-container {
      max-width: 800px;
      margin: 0 auto;
      background: white;
      border-radius: 8px;
      box-shadow: 0 2px 4px rgba(0,0,0,0.1);
      display: flex;
      flex-direction: column;
      height: calc(100vh - 100px);
    }
    #messages {
      flex: 1;
      overflow-y: auto;
      padding: 20px;
    }
    .message {
      margin-bottom: 16px;
      padding: 12px 16px;
      border-radius: 8px;
      max-width: 80%;
    }
    .message[data-message-author-role="user"] {
      background: #007bff;
      color: white;
      margin-left: auto;
    }
    .message[data-message-author-role="assistant"] {
      background: #e9ecef;
      color: #333;
    }
    .message.error {
      background: #dc3545;
      color: white;
    }
    #input-area {
      padding: 16px;
      border-top: 1px solid #ddd;
      display: flex;
      gap: 8px;
      align-items: flex-end;
    }
    #prompt-textarea {
      flex: 1;
      min-height: 44px;
      max-height: 200px;
      padding: 10px 12px;
      border: 1px solid #ddd;
      border-radius: 8px;
      resize: vertical;
      font-size: 14px;
      font-family: inherit;
    }
    #prompt-textarea:focus {
      outline: none;
      border-color: #007bff;
    }
    button {
      padding: 10px 20px;
      border: none;
      border-radius: 8px;
      font-size: 14px;
      cursor: pointer;
      transition: background 0.2s;
    }
    #send-button {
      background: #007bff;
      color: white;
    }
    #send-button:hover { background: #0056b3; }
    #send-button:disabled {
      background: #ccc;
      cursor: not-allowed;
    }
    #stop-button {
      background: #dc3545;
      color: white;
      display: none;
    }
    #stop-button:hover { background: #b02a37; }
    #stop-button.visible { display: inline-block; }
  </style>
</head>
<body>
  <h1>${title}</h1>
  <div id="chat-container">
    <div id="messages" data-testid="response-container">
      <!-- Messages appear here -->
    </div>
    <div id="input-area">
      <textarea
        id="prompt-textarea"
        data-testid="prompt-textarea"
        placeholder="Type a message..."
        rows="1"
      ></textarea>
      <button id="send-button" data-testid="send-button" type="button">Send</button>
      <button id="stop-button" data-testid="stop-button" type="button">Stop</button>
    </div>
  </div>

  <script>
    (function() {
      // Configuration from server
      const config = ${configJson};

      // DOM elements
      const messagesContainer = document.getElementById('messages');
      const promptTextarea = document.getElementById('prompt-textarea');
      const sendButton = document.getElementById('send-button');
      const stopButton = document.getElementById('stop-button');

      // State
      let isStreaming = false;
      let stopRequested = false;
      let currentStreamTimer = null;

      /**
       * Create a message element.
       * @param {string} role - 'user' or 'assistant'
       * @param {string} content - Message content
       * @returns {HTMLElement}
       */
      function createMessage(role, content) {
        const div = document.createElement('div');
        div.className = 'message';
        div.setAttribute('data-message-author-role', role);
        div.textContent = content;
        return div;
      }

      /**
       * Add a user message to the chat.
       * @param {string} content
       */
      function addUserMessage(content) {
        const msg = createMessage('user', content);
        messagesContainer.appendChild(msg);
        messagesContainer.scrollTop = messagesContainer.scrollHeight;
      }

      /**
       * Simulate streaming response word by word.
       * @param {string} prompt - The user's prompt (for echo)
       */
      function simulateStreamingResponse(prompt) {
        isStreaming = true;
        stopRequested = false;

        // Show stop button, disable send
        stopButton.classList.add('visible');
        sendButton.disabled = true;

        // Create assistant message container
        const assistantMsg = createMessage('assistant', '');
        messagesContainer.appendChild(assistantMsg);
        messagesContainer.scrollTop = messagesContainer.scrollHeight;

        // Check for error simulation
        if (config.fail) {
          setTimeout(() => {
            assistantMsg.textContent = 'Error: Simulated failure response';
            assistantMsg.classList.add('error');
            finishStreaming();
          }, config.delay * 2);
          return;
        }

        // Generate response text: "Echo: <prompt>" with additional context
        const responseText = 'Echo: ' + prompt;
        const words = responseText.split(/\\s+/).filter(w => w.length > 0);
        let wordIndex = 0;
        const displayedWords = [];

        // Stream words with delay
        currentStreamTimer = setInterval(() => {
          if (stopRequested) {
            displayedWords.push('[STOPPED]');
            assistantMsg.textContent = displayedWords.join(' ');
            clearInterval(currentStreamTimer);
            currentStreamTimer = null;
            finishStreaming();
            return;
          }

          if (wordIndex >= words.length) {
            clearInterval(currentStreamTimer);
            currentStreamTimer = null;
            finishStreaming();
            return;
          }

          displayedWords.push(words[wordIndex]);
          assistantMsg.textContent = displayedWords.join(' ');
          messagesContainer.scrollTop = messagesContainer.scrollHeight;
          wordIndex++;
        }, config.delay);
      }

      /**
       * Finish the streaming state and reset UI.
       */
      function finishStreaming() {
        isStreaming = false;
        stopRequested = false;
        stopButton.classList.remove('visible');
        sendButton.disabled = false;
        promptTextarea.focus();
      }

      /**
       * Handle form submission.
       */
      function handleSubmit() {
        const prompt = promptTextarea.value.trim();
        if (!prompt || isStreaming) return;

        // Clear input
        promptTextarea.value = '';

        // Add user message
        addUserMessage(prompt);

        // Start streaming response
        simulateStreamingResponse(prompt);
      }

      /**
       * Handle stop button click.
       */
      function handleStop() {
        if (isStreaming) {
          stopRequested = true;
        }
      }

      // Event listeners
      sendButton.addEventListener('click', handleSubmit);

      stopButton.addEventListener('click', handleStop);

      promptTextarea.addEventListener('keydown', (e) => {
        // Submit on Enter (without Shift)
        if (e.key === 'Enter' && !e.shiftKey) {
          e.preventDefault();
          handleSubmit();
        }
      });

      // Auto-resize textarea
      promptTextarea.addEventListener('input', () => {
        promptTextarea.style.height = 'auto';
        promptTextarea.style.height = Math.min(promptTextarea.scrollHeight, 200) + 'px';
      });
    })();
  </script>
</body>
</html>`;
}

function codexPage(title: string): string {
  return providerTemplate({
    title,
    textareaSelector: `data-testid="prompt-textarea"`,
    buttonSelector: `data-testid="send-button"`,
  });
}

function copilotPage(title: string): string {
  return providerTemplate({
    title,
    textareaSelector: `role="textbox"`,
    buttonSelector: `aria-label="Run"`,
  });
}

function cursorPage(title: string): string {
  return providerTemplate({
    title,
    textareaSelector: `data-testid="prompt-input"`,
    buttonSelector: `data-testid="send-button"`,
  });
}

function julesPage(title: string): string {
  return `
<!doctype html>
<html>
<body>
  <h1>${title}</h1>
  <form id="form">
    <input id="input" type="text" />
    <button type="submit">Submit</button>
  </form>
  <div id="stream"></div>
  <div id="result"></div>
  <script>
    const form = document.getElementById('form');
    const input = document.getElementById('input');
    const result = document.getElementById('result');
    const stream = document.getElementById('stream');
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      const text = input.value || '';
      simulateStream(stream, () => {
        result.textContent = text;
      });
    });
    function simulateStream(target, onComplete) {
      const chunks = ['processing', 'streaming', 'finalizing'];
      let idx = 0;
      const timer = setInterval(() => {
        target.textContent = chunks.slice(0, idx + 1).join(' ');
        if (idx === chunks.length - 1) {
          clearInterval(timer);
          target.dataset.complete = '1';
          onComplete();
        }
        idx += 1;
      }, 40);
    }
  </script>
</body>
</html>`;
}

function providerTemplate(opts: {
  title: string;
  textareaSelector: string;
  buttonSelector: string;
}): string {
  const textareaAttr = opts.textareaSelector;
  const buttonAttr = opts.buttonSelector;
  return `
<!doctype html>
<html>
<body>
  <h1>${opts.title}</h1>
  <form id="form">
    <textarea id="prompt" ${textareaAttr}></textarea>
    <button id="send" ${buttonAttr} type="submit">Send</button>
  </form>
  <div id="stream"></div>
  <div id="result"></div>
  <script>
    const form = document.getElementById('form');
    const prompt = document.getElementById('prompt');
    const stream = document.getElementById('stream');
    const result = document.getElementById('result');
    form.addEventListener('submit', (e) => {
      e.preventDefault();
      const text = prompt.value || '';
      simulateStream(stream, () => {
        result.textContent = text;
        console.log('submit', text);
      });
    });
    function simulateStream(target, onComplete) {
      const tokens = ['processing', 'tokens', 'complete'];
      let idx = 0;
      const timer = setInterval(() => {
        target.textContent = tokens.slice(0, idx + 1).join(' ');
        if (idx === tokens.length - 1) {
          clearInterval(timer);
          target.dataset.complete = '1';
          onComplete();
        }
        idx += 1;
      }, 40);
    }
  </script>
</body>
</html>`;
}

/**
 * Generate mock chat items for the sidebar.
 *
 * Creates a specified number of chat item links with proper selectors:
 * - href: /c/{uuid} format
 * - data-testid="conversation-item"
 * - class="conversation-item"
 *
 * UUIDs are generated as deterministic values for testing (chat-uuid-1, chat-uuid-2, etc.)
 *
 * @param count - Number of chat items to generate
 * @returns HTML string containing all chat item links
 */
function generateChatItems(count: number): string {
  if (count <= 0) {
    return '';
  }

  const items: string[] = [];
  for (let i = 1; i <= count; i++) {
    // Use a UUID-like format for the chat ID
    const uuid = `chat-uuid-${i}`;
    const title = `Chat ${i} Title`;
    items.push(
      `<a href="/c/${uuid}" class="conversation-item" data-testid="conversation-item">${title}</a>`,
    );
  }
  return items.join('\n      ');
}

/**
 * Generate mock ChatGPT main page.
 *
 * This page simulates the ChatGPT interface with login state detection.
 * Uses the same selectors as the real ChatGPT interface for testing:
 * - Logged in: [data-testid="profile-button"], img[alt*="User"]
 * - Logged out: [data-testid="login-button"], button:has-text("Log in")
 * - Input: [data-testid="prompt-textarea"]
 * - Submit: [data-testid="send-button"]
 *
 * @param config - ChatGPT configuration from query params
 * @returns HTML string
 */
function chatGptPage(config: ChatGptConfig): string {
  const authSection = config.loggedIn
    ? `
      <button data-testid="profile-button" aria-label="Open profile menu">
        <img alt="User avatar" src="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='32' height='32'%3E%3Ccircle cx='16' cy='16' r='16' fill='%2310a37f'/%3E%3C/svg%3E" />
        <span>${config.username}</span>
      </button>`
    : `
      <button data-testid="login-button">Log in</button>
      <button>Sign up</button>`;

  return `
<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <title>ChatGPT</title>
  <style>
    * { box-sizing: border-box; }
    body {
      font-family: system-ui, -apple-system, sans-serif;
      margin: 0;
      padding: 0;
      background: #343541;
      color: white;
      min-height: 100vh;
    }
    header {
      display: flex;
      justify-content: space-between;
      align-items: center;
      padding: 12px 16px;
      border-bottom: 1px solid #565869;
    }
    .logo { font-weight: bold; font-size: 18px; }
    .auth-buttons { display: flex; gap: 8px; align-items: center; }
    .auth-buttons button {
      padding: 8px 16px;
      border: none;
      border-radius: 4px;
      cursor: pointer;
      font-size: 14px;
    }
    .auth-buttons button[data-testid="profile-button"] {
      display: flex;
      align-items: center;
      gap: 8px;
      background: transparent;
      color: white;
    }
    .auth-buttons button[data-testid="profile-button"] img {
      width: 32px;
      height: 32px;
      border-radius: 50%;
    }
    .auth-buttons button[data-testid="login-button"] {
      background: #10a37f;
      color: white;
    }
    main {
      display: flex;
      flex-direction: column;
      align-items: center;
      padding: 40px 20px;
    }
    nav[aria-label="Chat history"] {
      position: fixed;
      left: 0;
      top: 0;
      bottom: 0;
      width: 260px;
      background: #202123;
      padding: 16px;
      display: ${config.loggedIn ? 'block' : 'none'};
    }
    .new-chat-btn {
      width: 100%;
      padding: 12px;
      background: transparent;
      border: 1px solid #565869;
      border-radius: 6px;
      color: white;
      cursor: pointer;
      margin-bottom: 16px;
    }
    .conversation-list {
      display: flex;
      flex-direction: column;
      gap: 4px;
    }
    .conversation-item {
      padding: 10px;
      border-radius: 6px;
      color: #ececf1;
      text-decoration: none;
    }
    .conversation-item:hover {
      background: #343541;
    }
    .chat-container {
      max-width: 768px;
      width: 100%;
      margin-left: ${config.loggedIn ? '260px' : '0'};
    }
    #messages {
      margin-bottom: 20px;
    }
    .message {
      margin-bottom: 16px;
      padding: 16px;
      border-radius: 8px;
    }
    .message[data-message-author-role="user"] {
      background: #343541;
    }
    .message[data-message-author-role="assistant"] {
      background: #444654;
    }
    #input-area {
      display: flex;
      gap: 12px;
      align-items: flex-end;
    }
    #prompt-textarea {
      flex: 1;
      padding: 12px 16px;
      background: #40414f;
      border: 1px solid #565869;
      border-radius: 12px;
      color: white;
      font-size: 16px;
      resize: none;
      min-height: 52px;
    }
    #prompt-textarea:focus {
      outline: none;
      border-color: #10a37f;
    }
    #send-button {
      padding: 12px 16px;
      background: #10a37f;
      border: none;
      border-radius: 8px;
      color: white;
      cursor: pointer;
    }
    #send-button:disabled {
      background: #565869;
      cursor: not-allowed;
    }
    #stop-button {
      display: none;
      padding: 12px 16px;
      background: #dc3545;
      border: none;
      border-radius: 8px;
      color: white;
      cursor: pointer;
    }
  </style>
</head>
<body>
  <header>
    <div class="logo">ChatGPT</div>
    <div class="auth-buttons">
      ${authSection}
    </div>
  </header>

  ${
    config.loggedIn
      ? `
  <nav aria-label="Chat history" data-testid="chat-history">
    <button class="new-chat-btn" data-testid="new-chat-button">+ New chat</button>
    <div class="conversation-list">
      ${generateChatItems(config.chats)}
    </div>
  </nav>
  `
      : ''
  }

  <main>
    <div class="chat-container">
      <div id="messages" data-testid="response-container">
        <!-- Messages appear here -->
      </div>
      <div id="input-area">
        <textarea
          id="prompt-textarea"
          data-testid="prompt-textarea"
          placeholder="Message ChatGPT..."
          rows="1"
        ></textarea>
        <button id="send-button" data-testid="send-button" type="button" aria-label="Send">Send</button>
        <button id="stop-button" data-testid="stop-button" type="button" aria-label="Stop">Stop</button>
      </div>
    </div>
  </main>

  <script>
    (function() {
      // Handle new chat button click
      const newChatBtn = document.querySelector('[data-testid="new-chat-button"]');
      if (newChatBtn) {
        newChatBtn.addEventListener('click', function(e) {
          e.preventDefault();
          // Clear messages
          const messagesContainer = document.getElementById('messages');
          if (messagesContainer) {
            messagesContainer.innerHTML = '';
          }
          // Clear input
          const promptTextarea = document.getElementById('prompt-textarea');
          if (promptTextarea) {
            promptTextarea.value = '';
          }
          // Update URL to root (simulating new chat navigation)
          // Use replaceState to update URL without page reload
          window.history.pushState({}, '', '/chatgpt');
        });
      }
    })();
  </script>
</body>
</html>`;
}

/**
 * Generate mock ChatGPT settings page.
 *
 * This page simulates the ChatGPT settings interface for login verification.
 * Uses selectors:
 * - [data-testid="settings-page"] - Settings page indicator
 * - [data-testid="profile-button"] - Profile button when logged in
 * - [data-testid="login-button"] - Login button when logged out
 *
 * @param config - ChatGPT configuration from query params
 * @returns HTML string
 */
function chatGptSettingsPage(config: ChatGptConfig): string {
  const authSection = config.loggedIn
    ? `
      <button data-testid="profile-button" aria-label="Open profile menu">
        <img alt="User avatar" src="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='32' height='32'%3E%3Ccircle cx='16' cy='16' r='16' fill='%2310a37f'/%3E%3C/svg%3E" />
        <span>${config.username}</span>
      </button>`
    : `
      <button data-testid="login-button">Log in</button>
      <button>Sign up</button>`;

  const settingsContent = config.loggedIn
    ? `
      <div class="settings-section">
        <h2>Account</h2>
        <div class="setting-item">
          <span>Email</span>
          <span>${config.username}@example.com</span>
        </div>
        <div class="setting-item">
          <span>Name</span>
          <span>${config.username}</span>
        </div>
      </div>
      <div class="settings-section">
        <h2>Data Controls</h2>
        <button>Export data</button>
        <button>Delete account</button>
      </div>`
    : `
      <div class="login-prompt">
        <h2>Please log in</h2>
        <p>You need to be logged in to access settings.</p>
        <button data-testid="login-button">Log in</button>
      </div>`;

  return `
<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <title>Settings - ChatGPT</title>
  <style>
    * { box-sizing: border-box; }
    body {
      font-family: system-ui, -apple-system, sans-serif;
      margin: 0;
      padding: 0;
      background: #343541;
      color: white;
      min-height: 100vh;
    }
    header {
      display: flex;
      justify-content: space-between;
      align-items: center;
      padding: 12px 16px;
      border-bottom: 1px solid #565869;
    }
    .logo { font-weight: bold; font-size: 18px; }
    .auth-buttons { display: flex; gap: 8px; align-items: center; }
    .auth-buttons button {
      padding: 8px 16px;
      border: none;
      border-radius: 4px;
      cursor: pointer;
      font-size: 14px;
    }
    .auth-buttons button[data-testid="profile-button"] {
      display: flex;
      align-items: center;
      gap: 8px;
      background: transparent;
      color: white;
    }
    .auth-buttons button[data-testid="profile-button"] img {
      width: 32px;
      height: 32px;
      border-radius: 50%;
    }
    .auth-buttons button[data-testid="login-button"] {
      background: #10a37f;
      color: white;
    }
    main {
      max-width: 800px;
      margin: 0 auto;
      padding: 40px 20px;
    }
    h1 { margin-top: 0; }
    .settings-section {
      background: #40414f;
      border-radius: 8px;
      padding: 20px;
      margin-bottom: 20px;
    }
    .settings-section h2 {
      margin-top: 0;
      font-size: 18px;
      border-bottom: 1px solid #565869;
      padding-bottom: 12px;
    }
    .setting-item {
      display: flex;
      justify-content: space-between;
      padding: 12px 0;
      border-bottom: 1px solid #565869;
    }
    .setting-item:last-child {
      border-bottom: none;
    }
    .settings-section button {
      padding: 10px 20px;
      background: #10a37f;
      border: none;
      border-radius: 6px;
      color: white;
      cursor: pointer;
      margin-right: 10px;
      margin-top: 10px;
    }
    .login-prompt {
      text-align: center;
      padding: 60px 20px;
    }
    .login-prompt button {
      padding: 12px 32px;
      background: #10a37f;
      border: none;
      border-radius: 6px;
      color: white;
      cursor: pointer;
      font-size: 16px;
    }
  </style>
</head>
<body>
  <header>
    <div class="logo">ChatGPT</div>
    <div class="auth-buttons">
      ${authSection}
    </div>
  </header>

  <main data-testid="settings-page">
    <h1>Settings</h1>
    ${settingsContent}
  </main>
</body>
</html>`;
}

/**
 * Generate mock chat messages for the chat page.
 *
 * Creates a specified number of message pairs (user + assistant) with:
 * - User messages: data-message-author-role="user"
 * - Assistant messages: data-message-author-role="assistant"
 * - Optional data-message-id attributes for each message
 *
 * Messages are generated with deterministic content for testing.
 *
 * @param count - Number of message pairs to generate (each pair = 1 user + 1 assistant)
 * @returns HTML string containing all message elements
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
      `<div class="message" data-message-author-role="assistant" data-message-id="assistant-msg-${i}">Assistant response ${i}: This is a test answer with some **markdown** content and \`code\`.</div>`,
    );
  }
  return messages.join('\n        ');
}

/**
 * Generate mock ChatGPT chat page with messages.
 *
 * This page simulates a loaded ChatGPT conversation with messages.
 * Uses the same selectors as the real ChatGPT interface:
 * - Messages: [data-message-author-role="user|assistant|system"]
 * - Message ID: [data-message-id="..."]
 *
 * Query parameters:
 * - messages: Number of message pairs (user + assistant) to display (default: 2)
 * - logged_in: Whether user is logged in (default: true)
 * - username: Username to display when logged in (default: 'TestUser')
 *
 * @param config - Chat page configuration from URL
 * @returns HTML string
 */
function chatGptChatPage(config: ChatGptChatPageConfig): string {
  const authSection = config.loggedIn
    ? `
      <button data-testid="profile-button" aria-label="Open profile menu">
        <img alt="User avatar" src="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='32' height='32'%3E%3Ccircle cx='16' cy='16' r='16' fill='%2310a37f'/%3E%3C/svg%3E" />
        <span>${config.username}</span>
      </button>`
    : `
      <button data-testid="login-button">Log in</button>
      <button>Sign up</button>`;

  const chatTitle = `Chat ${config.chatId}`;
  const messagesHtml = generateChatMessages(config.messages);

  return `
<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <title>${chatTitle} | ChatGPT</title>
  <style>
    * { box-sizing: border-box; }
    body {
      font-family: system-ui, -apple-system, sans-serif;
      margin: 0;
      padding: 0;
      background: #343541;
      color: white;
      min-height: 100vh;
    }
    header {
      display: flex;
      justify-content: space-between;
      align-items: center;
      padding: 12px 16px;
      border-bottom: 1px solid #565869;
    }
    .logo { font-weight: bold; font-size: 18px; }
    .auth-buttons { display: flex; gap: 8px; align-items: center; }
    .auth-buttons button {
      padding: 8px 16px;
      border: none;
      border-radius: 4px;
      cursor: pointer;
      font-size: 14px;
    }
    .auth-buttons button[data-testid="profile-button"] {
      display: flex;
      align-items: center;
      gap: 8px;
      background: transparent;
      color: white;
    }
    .auth-buttons button[data-testid="profile-button"] img {
      width: 32px;
      height: 32px;
      border-radius: 50%;
    }
    .auth-buttons button[data-testid="login-button"] {
      background: #10a37f;
      color: white;
    }
    nav[aria-label="Chat history"] {
      position: fixed;
      left: 0;
      top: 0;
      bottom: 0;
      width: 260px;
      background: #202123;
      padding: 16px;
      display: ${config.loggedIn ? 'block' : 'none'};
    }
    .new-chat-btn {
      width: 100%;
      padding: 12px;
      background: transparent;
      border: 1px solid #565869;
      border-radius: 6px;
      color: white;
      cursor: pointer;
      margin-bottom: 16px;
    }
    main {
      max-width: 768px;
      margin: 0 auto;
      padding: 40px 20px;
      margin-left: ${config.loggedIn ? '260px' : '0'};
    }
    h1 {
      margin-top: 0;
      font-size: 24px;
      color: #ececf1;
    }
    #messages {
      margin-bottom: 20px;
    }
    .message {
      margin-bottom: 16px;
      padding: 16px;
      border-radius: 8px;
      line-height: 1.6;
    }
    .message[data-message-author-role="user"] {
      background: #343541;
      border: 1px solid #565869;
    }
    .message[data-message-author-role="assistant"] {
      background: #444654;
    }
    .message[data-message-author-role="system"] {
      background: #565869;
      font-style: italic;
    }
    #input-area {
      display: flex;
      gap: 12px;
      align-items: flex-end;
      margin-top: 20px;
    }
    #prompt-textarea {
      flex: 1;
      padding: 12px 16px;
      background: #40414f;
      border: 1px solid #565869;
      border-radius: 12px;
      color: white;
      font-size: 16px;
      resize: none;
      min-height: 52px;
    }
    #prompt-textarea:focus {
      outline: none;
      border-color: #10a37f;
    }
    #send-button {
      padding: 12px 16px;
      background: #10a37f;
      border: none;
      border-radius: 8px;
      color: white;
      cursor: pointer;
    }
    #send-button:disabled {
      background: #565869;
      cursor: not-allowed;
    }
    #stop-button {
      display: none;
      padding: 12px 16px;
      background: #dc3545;
      border: none;
      border-radius: 8px;
      color: white;
      cursor: pointer;
    }
  </style>
</head>
<body>
  <header>
    <div class="logo">ChatGPT</div>
    <div class="auth-buttons">
      ${authSection}
    </div>
  </header>

  ${
    config.loggedIn
      ? `
  <nav aria-label="Chat history" data-testid="chat-history">
    <button class="new-chat-btn" data-testid="new-chat-button">+ New chat</button>
  </nav>
  `
      : ''
  }

  <main>
    <h1>${chatTitle}</h1>
    <div id="messages" data-testid="response-container">
        ${messagesHtml}
    </div>
    <div id="input-area">
      <textarea
        id="prompt-textarea"
        data-testid="prompt-textarea"
        placeholder="Message ChatGPT..."
        rows="1"
      ></textarea>
      <button id="send-button" data-testid="send-button" type="button" aria-label="Send">Send</button>
      <button id="stop-button" data-testid="stop-button" type="button" aria-label="Stop">Stop</button>
    </div>
  </main>

  <script>
    (function() {
      // Handle new chat button click
      const newChatBtn = document.querySelector('[data-testid="new-chat-button"]');
      if (newChatBtn) {
        newChatBtn.addEventListener('click', function(e) {
          e.preventDefault();
          // Clear messages
          const messagesContainer = document.getElementById('messages');
          if (messagesContainer) {
            messagesContainer.innerHTML = '';
          }
          // Clear input
          const promptTextarea = document.getElementById('prompt-textarea');
          if (promptTextarea) {
            promptTextarea.value = '';
          }
          // Clear the title
          const titleEl = document.querySelector('main h1');
          if (titleEl) {
            titleEl.textContent = 'New chat';
          }
          // Update URL to root (simulating new chat navigation)
          // Use pushState to update URL without page reload
          window.history.pushState({}, '', '/chatgpt');
        });
      }
    })();
  </script>
</body>
</html>`;
}
