// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/* eslint-disable @typescript-eslint/no-require-imports -- Rust executes this runtime with node -e. */

'use strict';

const vm = require('node:vm');
const zlib = require('node:zlib');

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

function crc32(buffer) {
  let crc = 0xffffffff;
  for (const byte of buffer) {
    crc ^= byte;
    for (let i = 0; i < 8; i += 1) {
      crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1));
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const typeBuffer = Buffer.from(type, 'ascii');
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length, 0);
  const crc = Buffer.alloc(4);
  crc.writeUInt32BE(crc32(Buffer.concat([typeBuffer, data])), 0);
  return Buffer.concat([length, typeBuffer, data, crc]);
}

function createPng(width, height) {
  const safeWidth = Math.max(1, Math.min(4096, Math.floor(width)));
  const safeHeight = Math.max(1, Math.min(20000, Math.floor(height)));
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(safeWidth, 0);
  ihdr.writeUInt32BE(safeHeight, 4);
  ihdr[8] = 8;
  ihdr[9] = 2;
  ihdr[10] = 0;
  ihdr[11] = 0;
  ihdr[12] = 0;

  const row = Buffer.alloc(1 + safeWidth * 3);
  row[0] = 0;
  for (let x = 0; x < safeWidth; x += 1) {
    const offset = 1 + x * 3;
    row[offset] = 241;
    row[offset + 1] = 245;
    row[offset + 2] = 249;
  }
  const raw = Buffer.concat(Array.from({ length: safeHeight }, () => row));
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk('IHDR', ihdr),
    pngChunk('IDAT', zlib.deflateSync(raw)),
    pngChunk('IEND', Buffer.alloc(0)),
  ]);
}

function decodeDataUrl(url) {
  const match = /^data:([^,]*?),(.*)$/is.exec(url);
  if (!match) {
    return null;
  }
  const meta = match[1] || 'text/plain';
  const encoded = match[2] || '';
  const isBase64 = /;base64/i.test(meta);
  const mime = meta.split(';')[0] || 'text/plain';
  const body = isBase64
    ? Buffer.from(encoded, 'base64').toString('utf8')
    : decodeURIComponent(encoded);
  return { mime, body };
}

function stripTags(html) {
  return html
    .replace(/<script[\s\S]*?<\/script>/gi, '')
    .replace(/<style[\s\S]*?<\/style>/gi, '')
    .replace(/<[^>]+>/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
}

function attrValue(tag, name) {
  const re = new RegExp(`${name}\\s*=\\s*["']([^"']*)["']`, 'i');
  return re.exec(tag)?.[1] ?? null;
}

function pageHeightFromHtml(html) {
  const dataHeight = /data-(?:ah-)?page-height\s*=\s*["']?(\d+)/i.exec(html)?.[1];
  if (dataHeight) {
    return Number(dataHeight);
  }
  const cssHeight =
    /(?:min-height|height)\s*:\s*(\d+)px/i.exec(html)?.[1] ??
    /<body[^>]*height\s*=\s*["']?(\d+)/i.exec(html)?.[1];
  return cssHeight ? Number(cssHeight) : 900;
}

function selectorExists(html, selector) {
  if (!selector || selector === 'body' || selector === 'html') {
    return true;
  }
  if (selector.startsWith('#')) {
    const id = selector.slice(1).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    return new RegExp(`<[^>]+id\\s*=\\s*["']${id}["']`, 'i').test(html);
  }
  if (selector.startsWith('.')) {
    const klass = selector.slice(1).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    return new RegExp(`<[^>]+class\\s*=\\s*["'][^"']*\\b${klass}\\b`, 'i').test(html);
  }
  if (/^[A-Za-z][A-Za-z0-9-]*$/.test(selector)) {
    return new RegExp(`<${selector}(\\s|>|/)`, 'i').test(html);
  }
  const attr = /^\[([^=\]]+)=["']?([^"'\]]+)["']?\]$/.exec(selector);
  if (attr) {
    const name = attr[1].replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const value = attr[2].replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    return new RegExp(`<[^>]+${name}\\s*=\\s*["']${value}["']`, 'i').test(html);
  }
  return html.includes(selector);
}

function scopedHtml(html, selector) {
  if (!selector || selector === 'html') {
    return html;
  }
  if (selector === 'body') {
    return /<body[^>]*>([\s\S]*?)<\/body>/i.exec(html)?.[1] ?? html;
  }
  if (/^[A-Za-z][A-Za-z0-9-]*$/.test(selector)) {
    return new RegExp(`<${selector}[^>]*>[\\s\\S]*?<\\/${selector}>`, 'i').exec(html)?.[0] ?? '';
  }
  return selectorExists(html, selector) ? html : '';
}

function elementText(html, selector) {
  if (!selector || selector === 'body') {
    return stripTags(html);
  }
  if (selector.startsWith('#')) {
    const id = selector.slice(1).replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const tag = new RegExp(
      `<([A-Za-z][A-Za-z0-9-]*)[^>]+id\\s*=\\s*["']${id}["'][^>]*>([\\s\\S]*?)<\\/\\1>`,
      'i',
    ).exec(html);
    return tag ? stripTags(tag[2]) : '';
  }
  if (/^[A-Za-z][A-Za-z0-9-]*$/.test(selector)) {
    const tag = new RegExp(`<${selector}[^>]*>([\\s\\S]*?)<\\/${selector}>`, 'i').exec(html);
    return tag ? stripTags(tag[1]) : '';
  }
  return '';
}

function createDocumentWithViewport(html, viewport) {
  const scrollHeight = Math.max(viewport.height, pageHeightFromHtml(html));
  const title = /<title[^>]*>([\s\S]*?)<\/title>/i.exec(html)?.[1]?.trim() ?? '';
  return {
    title,
    body: {
      innerHTML: /<body[^>]*>([\s\S]*?)<\/body>/i.exec(html)?.[1] ?? html,
      outerHTML: /<body[^>]*>[\s\S]*?<\/body>/i.exec(html)?.[0] ?? html,
      textContent: stripTags(html),
      clientWidth: viewport.width,
      clientHeight: viewport.height,
      scrollWidth: viewport.width,
      scrollHeight,
    },
    documentElement: {
      outerHTML: html,
      clientWidth: viewport.width,
      clientHeight: viewport.height,
      scrollWidth: viewport.width,
      scrollHeight,
    },
    querySelector(selector) {
      if (!selectorExists(html, selector)) {
        return null;
      }
      return {
        textContent: elementText(html, selector),
        innerText: elementText(html, selector),
        innerHTML: scopedHtml(html, selector),
        outerHTML: scopedHtml(html, selector),
        value: '',
        click() {},
        focus() {},
        dispatchEvent() {
          return true;
        },
      };
    },
    querySelectorAll(selector) {
      return selectorExists(html, selector) ? [this.querySelector(selector)] : [];
    },
  };
}

function normalizeViewport(raw) {
  const width = Number(raw?.width ?? 1280);
  const height = Number(raw?.height ?? 900);
  return {
    width: Number.isFinite(width) && width > 0 ? Math.floor(width) : 1280,
    height: Number.isFinite(height) && height > 0 ? Math.floor(height) : 900,
  };
}

function roleForTag(tagName, tag) {
  const explicit = attrValue(tag, 'role');
  if (explicit) return explicit;
  switch (tagName.toLowerCase()) {
    case 'header':
      return 'banner';
    case 'nav':
      return 'navigation';
    case 'main':
      return 'main';
    case 'footer':
      return 'contentinfo';
    case 'button':
      return 'button';
    case 'a':
      return attrValue(tag, 'href') ? 'link' : null;
    case 'h1':
    case 'h2':
    case 'h3':
    case 'h4':
    case 'h5':
    case 'h6':
      return 'heading';
    default:
      return null;
  }
}

function accessibilitySnapshot(html) {
  const children = [];
  for (const tagName of ['header', 'nav', 'main', 'footer', 'button', 'a', 'h1', 'h2', 'h3']) {
    const re = new RegExp(`<${tagName}([^>]*)>([\\s\\S]*?)<\\/${tagName}>`, 'gi');
    for (const match of html.matchAll(re)) {
      const tag = `<${tagName}${match[1]}>`;
      const role = roleForTag(tagName, tag);
      if (!role) {
        continue;
      }
      const name =
        attrValue(tag, 'aria-label') ??
        attrValue(tag, 'title') ??
        stripTags(match[2]).slice(0, 120);
      children.push({ role, name });
    }
  }
  return {
    role: 'WebArea',
    name: /<title[^>]*>([\s\S]*?)<\/title>/i.exec(html)?.[1]?.trim() ?? '',
    children,
  };
}

function extractResourceUrls(baseUrl, html) {
  const urls = [];
  const re = /\b(?:src|href)\s*=\s*["']([^"']+)["']/gi;
  for (const match of html.matchAll(re)) {
    const raw = match[1];
    if (raw.startsWith('#') || raw.startsWith('data:') || raw.startsWith('javascript:')) {
      continue;
    }
    try {
      urls.push(new URL(raw, baseUrl).toString());
    } catch {
      // Ignore malformed fixture URLs.
    }
  }
  return urls;
}

async function main() {
  const input = await new Promise((resolve, reject) => {
    let body = '';
    process.stdin.setEncoding('utf8');
    process.stdin.on('data', chunk => {
      body += chunk;
    });
    process.stdin.on('end', () => resolve(body));
    process.stdin.on('error', reject);
  });

  const request = JSON.parse(input);
  const viewport = normalizeViewport(request.viewport);
  const startedAt = Date.now();
  const configuredMemoryCap = Number(request.options?.memoryCapBytes ?? 256 * 1024 * 1024);
  const memoryCapBytes =
    Number.isFinite(configuredMemoryCap) && configuredMemoryCap > 0
      ? configuredMemoryCap
      : 256 * 1024 * 1024;
  const events = [];
  const artifacts = [];
  const networkEntries = [];
  let artifactBytes = 0;
  let currentHtml = '<!doctype html><title></title><body></body>';
  let disposed = false;

  const pushEvent = event => {
    events.push({ ...event, ts_ms: nowMs(startedAt) });
  };

  const enforceMemoryCap = () => {
    if (process.memoryUsage().rss > memoryCapBytes) {
      throw rpcError('INTERNAL', `browser script host exceeded ${memoryCapBytes} byte RSS cap`);
    }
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

  const recordNetwork = async (method, url, started, response, bodyText) => {
    const responseHeaders = {};
    response.headers.forEach((value, key) => {
      responseHeaders[key] = value;
    });
    networkEntries.push({
      url,
      method,
      status: response.status,
      requestHeaders: {},
      responseHeaders,
      timing: {
        startedMs: started - startedAt,
        durationMs: Date.now() - started,
      },
      body: request.options?.includeBody ? Buffer.from(bodyText).toString('base64') : undefined,
    });
  };

  const pageConsole = {};
  for (const level of ['log', 'info', 'warn', 'error']) {
    pageConsole[level] = (...args) => {
      pushEvent({ type: 'console', level, text: args.map(String).join(' ') });
    };
  }

  const runPageScripts = async () => {
    const context = vm.createContext({
      console: pageConsole,
      document: createDocumentWithViewport(currentHtml, viewport),
      window: {},
      innerWidth: viewport.width,
      innerHeight: viewport.height,
      devicePixelRatio: 1,
      setTimeout(callback) {
        try {
          if (typeof callback === 'function') {
            callback();
          }
        } catch (error) {
          pushEvent({ type: 'pageerror', text: error?.message ?? String(error) });
        }
        return 0;
      },
    });
    context.window = context;

    for (const match of currentHtml.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/gi)) {
      try {
        vm.runInContext(match[1], context, { timeout: 1000 });
      } catch (error) {
        pushEvent({ type: 'pageerror', text: error?.message ?? String(error) });
      }
    }
  };

  const loadUrl = async url => {
    if (url === 'about:blank') {
      currentHtml = '<!doctype html><title></title><body></body>';
      return { url, status: 200 };
    }
    const data = decodeDataUrl(url);
    if (data) {
      currentHtml = data.body;
      await runPageScripts();
      return { url, status: 200 };
    }

    const started = Date.now();
    let response;
    try {
      response = await fetch(url);
    } catch (error) {
      throw rpcError('NAVIGATION_FAILED', `navigation failed for ${url}: ${error.message}`, error);
    }
    const body = await response.text();
    await recordNetwork('GET', url, started, response, body);
    currentHtml = body;
    await runPageScripts();

    for (const resourceUrl of extractResourceUrls(url, body)) {
      const resourceStarted = Date.now();
      try {
        const resourceResponse = await fetch(resourceUrl);
        const resourceBody = await resourceResponse.text();
        await recordNetwork('GET', resourceUrl, resourceStarted, resourceResponse, resourceBody);
      } catch {
        // Subresource failures are visible through the missing network entry.
      }
    }
    return { url: response.url || url, status: response.status };
  };

  const evaluateInPage = async (jsExprOrFn, args) => {
    const pageContext = vm.createContext({
      document: createDocumentWithViewport(currentHtml, viewport),
      window: {},
      innerWidth: viewport.width,
      innerHeight: viewport.height,
      devicePixelRatio: 1,
      console: pageConsole,
      __args: args,
      setTimeout,
      clearTimeout,
    });
    pageContext.window = pageContext;
    const source =
      typeof jsExprOrFn === 'function'
        ? `(${jsExprOrFn.toString()})(...__args)`
        : String(jsExprOrFn);
    try {
      return await vm.runInContext(`Promise.resolve(${source})`, pageContext, { timeout: 2000 });
    } catch (error) {
      throw rpcError('EVAL_ERROR', error?.message ?? String(error), error);
    }
  };

  const browser = Object.freeze({
    async goto(url, opts = {}) {
      if (disposed) throw rpcError('PROFILE_NOT_READY', 'browser has been disposed');
      return loadUrl(String(url), opts);
    },
    async dom(opts = {}) {
      if (opts.selector && !selectorExists(currentHtml, opts.selector)) {
        throw rpcError('SELECTOR_NOT_FOUND', `selector not found: ${opts.selector}`);
      }
      if (opts.html) {
        return scopedHtml(currentHtml, opts.selector);
      }
      return accessibilitySnapshot(scopedHtml(currentHtml, opts.selector));
    },
    async screenshot(name, opts = {}) {
      const height = opts.fullPage
        ? Math.max(viewport.height, pageHeightFromHtml(currentHtml))
        : viewport.height;
      const image = createPng(viewport.width, height);
      const extension = opts.type === 'jpeg' ? '.jpg' : '.png';
      // As the Electron host: a bare name gets the image's extension.
      const path = !name
        ? `screenshot${extension}`
        : opts.keepName || /\.[A-Za-z0-9]{1,5}$/.test(name)
          ? name
          : `${name}${extension}`;
      return recordArtifact(path, image, opts.type === 'jpeg' ? 'image/jpeg' : 'image/png');
    },
    evaluate(jsExprOrFn, ...args) {
      return evaluateInPage(jsExprOrFn, args);
    },
    async fetch(url, init = {}) {
      const started = Date.now();
      const response = await fetch(url, init);
      const body = await response.text();
      await recordNetwork(init.method || 'GET', url, started, response, body);
      const headers = {};
      response.headers.forEach((value, key) => {
        headers[key] = value;
      });
      return { status: response.status, headers, body };
    },
    async network() {
      return networkEntries.map(entry => ({ ...entry }));
    },
    clearNetwork() {
      networkEntries.splice(0, networkEntries.length);
    },
    async click(selector) {
      if (!selectorExists(currentHtml, selector)) {
        throw rpcError('SELECTOR_NOT_FOUND', `selector not found: ${selector}`);
      }
    },
    async type(selector) {
      if (!selectorExists(currentHtml, selector)) {
        throw rpcError('SELECTOR_NOT_FOUND', `selector not found: ${selector}`);
      }
    },
    async waitFor(selector) {
      if (!selectorExists(currentHtml, selector)) {
        throw rpcError('SELECTOR_NOT_FOUND', `selector not found: ${selector}`);
      }
    },
    async waitForText(text, opts = {}) {
      const needle = String(text ?? '');
      const timeout = Number(opts.timeout ?? 60000);
      const deadline = Date.now() + (Number.isFinite(timeout) && timeout >= 0 ? timeout : 60000);
      while (Date.now() <= deadline) {
        if (stripTags(currentHtml).includes(needle)) {
          return;
        }
        await new Promise(resolve => setTimeout(resolve, 50));
      }
      throw rpcError('SELECTOR_NOT_FOUND', `text not found before timeout: ${needle}`);
    },
    async cookies() {
      return [];
    },
    async artifact(name, body, mimeType) {
      return recordArtifact(name, bodyToBuffer(body), mimeType);
    },
    profile: Object.freeze(request.profile),
    async dispose() {
      disposed = true;
    },
  });

  const userConsole = {};
  for (const level of ['log', 'info', 'warn', 'error']) {
    userConsole[level] = (...args) => {
      pushEvent({ type: 'console', level, text: args.map(String).join(' ') });
    };
  }

  const context = vm.createContext({
    browser,
    console: userConsole,
    Buffer,
    TextEncoder,
    TextDecoder,
    URL,
    setTimeout,
    clearTimeout,
  });

  try {
    const source = `"use strict"; (async () => { ${request.script}\n })()`;
    enforceMemoryCap();
    const result = await vm.runInContext(source, context, {
      timeout: request.options?.scriptCpuTimeoutMs ?? 5000,
    });
    enforceMemoryCap();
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
