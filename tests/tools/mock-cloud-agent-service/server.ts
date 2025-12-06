/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Simple mock provider site for deterministic Playwright tests.
// Serves minimal pages for Codex/Copilot/Cursor/Jules flows.
import http, { IncomingMessage, ServerResponse } from 'http';
import { AddressInfo } from 'net';

export interface MockServer {
  server: http.Server;
  port: number;
  close: () => Promise<void>;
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
  </ul>
</body></html>`;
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
