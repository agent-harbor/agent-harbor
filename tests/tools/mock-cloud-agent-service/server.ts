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
