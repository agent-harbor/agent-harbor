// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/* eslint-disable @typescript-eslint/no-require-imports -- Rust executes this runtime with node -e. */

'use strict';

const vm = require('node:vm');

const ARTIFACT_CAP_BYTES = 5 * 1024 * 1024;

function rpcError(code, message, cause) {
  const error = new Error(message);
  error.code = code;
  if (cause !== undefined) {
    error.cause = cause;
  }
  return error;
}

function nowMs(startedAt) {
  return Date.now() - startedAt;
}

function sanitizeArtifactName(name) {
  const raw = String(name || 'artifact').replaceAll('\\', '/');
  const leaf = raw.split('/').filter(Boolean).pop() || 'artifact';
  return leaf.replace(/[^A-Za-z0-9._-]/g, '_');
}

function inferMime(path, fallback) {
  if (fallback) {
    return fallback;
  }
  const lowered = path.toLowerCase();
  if (lowered.endsWith('.png')) return 'image/png';
  if (lowered.endsWith('.jpg') || lowered.endsWith('.jpeg')) return 'image/jpeg';
  if (lowered.endsWith('.json')) return 'application/json';
  if (lowered.endsWith('.html')) return 'text/html';
  if (lowered.endsWith('.txt')) return 'text/plain';
  return 'application/octet-stream';
}

function bodyToBuffer(body) {
  if (Buffer.isBuffer(body)) {
    return body;
  }
  if (body instanceof Uint8Array) {
    return Buffer.from(body);
  }
  if (typeof body === 'string') {
    return Buffer.from(body, 'utf8');
  }
  return Buffer.from(JSON.stringify(body), 'utf8');
}

function launchArgs() {
  const explicit = process.env.AH_BROWSER_PLAYWRIGHT_ARGS;
  if (explicit) {
    return explicit.split(/\s+/).filter(Boolean);
  }
  if (process.env.CI) {
    return [
      '--no-sandbox',
      '--disable-setuid-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--no-zygote',
      '--disable-features=VizDisplayCompositor',
    ];
  }
  return [];
}

function launchOptions(useFirefox) {
  const executablePath = useFirefox
    ? process.env.PLAYWRIGHT_FIREFOX_EXECUTABLE
    : process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE ||
      process.env.PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH;
  return {
    headless: process.env.PLAYWRIGHT_HEADLESS !== 'false',
    ...(executablePath ? { executablePath } : {}),
    ...(useFirefox ? {} : { args: launchArgs() }),
  };
}

async function readStdin() {
  return new Promise((resolve, reject) => {
    let body = '';
    process.stdin.setEncoding('utf8');
    process.stdin.on('data', chunk => {
      body += chunk;
    });
    process.stdin.on('end', () => resolve(body));
    process.stdin.on('error', reject);
  });
}

function normalizeWaitUntil(value) {
  if (['load', 'domcontentloaded', 'networkidle', 'commit'].includes(value)) {
    return value;
  }
  return 'domcontentloaded';
}

async function main() {
  const request = JSON.parse(await readStdin());
  const startedAt = Date.now();
  const events = [];
  const artifacts = [];
  const networkEntries = [];
  const requestStartedAt = new WeakMap();
  let artifactBytes = 0;
  let playwrightBrowser;

  const pushEvent = event => {
    events.push({ ...event, ts_ms: nowMs(startedAt) });
  };

  const recordArtifact = (name, body, mimeType) => {
    const path = sanitizeArtifactName(name);
    const bytes = body.length;
    if (artifactBytes + bytes > ARTIFACT_CAP_BYTES) {
      throw rpcError(
        'INTERNAL',
        `artifact output exceeds 5 MiB cap (${artifactBytes + bytes} bytes)`,
      );
    }
    artifactBytes += bytes;
    const mime = inferMime(path, mimeType);
    artifacts.push({
      name: path.replace(/\.[^.]+$/, '') || path,
      path,
      mime,
      bytes,
      body_base64: body.toString('base64'),
    });
    return { path };
  };

  try {
    const playwright = require('playwright');
    const useFirefox = process.env.PLAYWRIGHT_USE_FIREFOX === '1';
    const browserType = useFirefox ? playwright.firefox : playwright.chromium;
    playwrightBrowser = await browserType.launch(launchOptions(useFirefox));
    const context = await playwrightBrowser.newContext({
      viewport: { width: 1280, height: 900 },
      ignoreHTTPSErrors: true,
    });
    const page = await context.newPage();

    page.on('console', msg => {
      pushEvent({ type: 'console', level: msg.type(), text: msg.text() });
    });
    page.on('pageerror', error => {
      pushEvent({ type: 'pageerror', text: error?.message ?? String(error) });
    });
    page.on('dialog', async dialog => {
      pushEvent({ type: 'dialog', message: dialog.message(), dialog_type: dialog.type() });
      await dialog.dismiss().catch(() => undefined);
    });
    page.on('request', req => {
      requestStartedAt.set(req, Date.now());
    });
    page.on('response', async response => {
      const req = response.request();
      const responseHeaders = await response.allHeaders().catch(() => ({}));
      let body;
      if (request.options?.includeBody) {
        body = await response
          .body()
          .then(bytes => Buffer.from(bytes).toString('base64'))
          .catch(() => undefined);
      }
      networkEntries.push({
        url: response.url(),
        method: req.method(),
        status: response.status(),
        requestHeaders: await req.allHeaders().catch(() => ({})),
        responseHeaders,
        timing: {
          startedMs: (requestStartedAt.get(req) ?? Date.now()) - startedAt,
          durationMs: Date.now() - (requestStartedAt.get(req) ?? Date.now()),
        },
        body,
      });
    });

    const browser = Object.freeze({
      async goto(url, opts = {}) {
        try {
          const response = await page.goto(String(url), {
            waitUntil: normalizeWaitUntil(opts.waitUntil),
            timeout: Number(opts.timeout ?? request.options?.timeoutMs ?? 60000),
          });
          return { url: page.url(), status: response?.status() ?? 0 };
        } catch (error) {
          throw rpcError(
            error?.name === 'TimeoutError' ? 'TIMEOUT' : 'NAVIGATION_FAILED',
            `navigation failed for ${url}: ${error?.message ?? String(error)}`,
            error,
          );
        }
      },
      async dom(opts = {}) {
        if (opts.selector) {
          const locator = page.locator(String(opts.selector)).first();
          if ((await locator.count()) === 0) {
            throw rpcError('SELECTOR_NOT_FOUND', `selector not found: ${opts.selector}`);
          }
          if (opts.html) {
            return await locator.evaluate(node => node.outerHTML);
          }
          return {
            role: await locator.getAttribute('role'),
            name: (await locator.textContent())?.trim() ?? '',
          };
        }
        if (opts.html) {
          return await page.content();
        }
        const title = await page.title();
        const text = await page
          .locator('body')
          .innerText()
          .catch(() => '');
        return { role: 'document', name: title, text };
      },
      async screenshot(name, opts = {}) {
        const type = opts.type === 'jpeg' ? 'jpeg' : 'png';
        const body = await page.screenshot({
          fullPage: Boolean(opts.fullPage),
          type,
        });
        const path = name || (type === 'jpeg' ? 'screenshot.jpg' : 'screenshot.png');
        return recordArtifact(path, body, type === 'jpeg' ? 'image/jpeg' : 'image/png');
      },
      async evaluate(jsExprOrFn, ...args) {
        try {
          if (typeof jsExprOrFn === 'function') {
            return await page.evaluate(
              ({ source, args: pageArgs }) => {
                const fn = (0, eval)(`(${source})`);
                return fn(...pageArgs);
              },
              { source: jsExprOrFn.toString(), args },
            );
          }
          return await page.evaluate(source => (0, eval)(source), String(jsExprOrFn));
        } catch (error) {
          throw rpcError('EVAL_ERROR', error?.message ?? String(error), error);
        }
      },
      async fetch(url, init = {}) {
        const started = Date.now();
        const response = await fetch(url, init);
        const body = await response.text();
        const headers = {};
        response.headers.forEach((value, key) => {
          headers[key] = value;
        });
        networkEntries.push({
          url: String(url),
          method: init.method || 'GET',
          status: response.status,
          requestHeaders: init.headers || {},
          responseHeaders: headers,
          timing: {
            startedMs: started - startedAt,
            durationMs: Date.now() - started,
          },
          body: request.options?.includeBody ? Buffer.from(body).toString('base64') : undefined,
        });
        return { status: response.status, headers, body };
      },
      async network() {
        return networkEntries.map(entry => ({ ...entry }));
      },
      clearNetwork() {
        networkEntries.splice(0, networkEntries.length);
      },
      async click(selector, opts = {}) {
        try {
          await page
            .locator(String(selector))
            .first()
            .click({
              timeout: Number(opts.timeout ?? request.options?.timeoutMs ?? 60000),
            });
        } catch (error) {
          throw rpcError('SELECTOR_NOT_FOUND', `selector not found: ${selector}`, error);
        }
      },
      async type(selector, text = '', opts = {}) {
        try {
          await page
            .locator(String(selector))
            .first()
            .fill(String(text), {
              timeout: Number(opts.timeout ?? request.options?.timeoutMs ?? 60000),
            });
        } catch (error) {
          throw rpcError('SELECTOR_NOT_FOUND', `selector not found: ${selector}`, error);
        }
      },
      async waitFor(selector, opts = {}) {
        const timeout = Number(opts.timeout ?? request.options?.timeoutMs ?? 60000);
        try {
          if (String(selector).startsWith('text=')) {
            await page.getByText(String(selector).slice(5), { exact: false }).first().waitFor({
              state: 'visible',
              timeout,
            });
            return;
          }
          await page.locator(String(selector)).first().waitFor({ state: 'visible', timeout });
        } catch (error) {
          throw rpcError('SELECTOR_NOT_FOUND', `selector not found: ${selector}`, error);
        }
      },
      async waitForText(text, opts = {}) {
        const timeout = Number(opts.timeout ?? request.options?.timeoutMs ?? 60000);
        try {
          await page.getByText(String(text), { exact: false }).first().waitFor({
            state: 'visible',
            timeout,
          });
        } catch (error) {
          throw rpcError('SELECTOR_NOT_FOUND', `text not found before timeout: ${text}`, error);
        }
      },
      async cookies() {
        return context.cookies();
      },
      async artifact(name, body, mimeType) {
        return recordArtifact(name, bodyToBuffer(body), mimeType);
      },
      profile: Object.freeze(request.profile),
      async dispose() {
        await playwrightBrowser?.close().catch(() => undefined);
        playwrightBrowser = undefined;
      },
    });

    const userConsole = {};
    for (const level of ['log', 'info', 'warn', 'error']) {
      userConsole[level] = (...args) => {
        pushEvent({ type: 'console', level, text: args.map(String).join(' ') });
      };
    }

    const scriptContext = vm.createContext({
      browser,
      console: userConsole,
      Buffer,
      TextEncoder,
      TextDecoder,
      URL,
      setTimeout,
      clearTimeout,
    });

    const source = `"use strict"; (async () => { ${request.script}\n })()`;
    const result = await vm.runInContext(source, scriptContext, {
      timeout: request.options?.scriptCpuTimeoutMs ?? 5000,
    });
    process.stdout.write(
      JSON.stringify({
        ok: true,
        result: result === undefined ? null : result,
        artifacts,
        events,
      }),
    );
  } catch (error) {
    process.stdout.write(
      JSON.stringify({
        ok: false,
        error: {
          code: error?.code || 'EVAL_ERROR',
          message: error?.message || String(error),
        },
        artifacts,
        events,
      }),
    );
  } finally {
    if (playwrightBrowser) {
      await playwrightBrowser.close().catch(() => undefined);
    }
  }
}

main().catch(error => {
  process.stdout.write(
    JSON.stringify({
      ok: false,
      error: {
        code: 'INTERNAL',
        message: error?.message || String(error),
      },
      artifacts: [],
      events: [],
    }),
  );
});
