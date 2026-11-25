/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The handoff remote view's text input, end to end through its real control
 * page (`browser-automation/remote-view.ts`, BRW-AREQ2;
 * issues/2026-11-25-the-remote-view-drops-pasted-and-typed-text.org).
 *
 * Two real Chromium pages: the **page under handoff**, a local fixture sign-in
 * form, and the **viewer**, the control page served by a real
 * `RemoteViewServer`. The server's `webContents.debugger` is a thin adapter
 * over a real CDP session on the page under handoff, so every
 * `Input.*` command the view sends is executed by Chromium; only Electron's
 * window bookkeeping (content size, offscreen) is supplied by the adapter.
 * The person's actions are real input to the viewer: a click on the canvas,
 * the platform paste shortcut with the text on the clipboard, and typed keys.
 * What is asserted is the value the fixture's password field ends up with.
 *
 * The fixture's sign-in field sits either in the top document or in a
 * cross-site iframe (another loopback host name, so Chromium puts it in its
 * own renderer process), the way sign-in widgets often do.
 *
 * Each test writes its own log (the commands the view sent, the field's
 * events) to its Playwright output directory; a failure names the file.
 */

import { test, expect, type CDPSession, type Page } from '@playwright/test';
import { appendFileSync } from 'fs';
import { createServer, type Server } from 'http';
import { randomBytes } from 'crypto';
import { EventEmitter } from 'events';
import type { WebContents } from 'electron';
import { RemoteViewServer } from '../browser-automation/remote-view';
import { launchTestBrowser } from '../browser-automation/adapters/__tests__/test-browser-utils';

const VIEWPORT = { width: 800, height: 600 };

/**
 * A generated dummy password: 160 characters drawn from letters, digits and
 * the ASCII symbols password generators use (including quotes, backslash and
 * the characters HTML and JSON escape), so nothing about it is special-cased.
 */
function dummyPassword(length: number): string {
  const alphabet =
    'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789' +
    '!"#$%&\'()*+,-./:;<=>?@[\\]^_`{|}~';
  const bytes = randomBytes(length);
  let out = '';
  for (let i = 0; i < length; i++) out += alphabet[bytes[i] % alphabet.length];
  // Every symbol at least once, whatever the random draw.
  return out.slice(0, length - 32) + '!"#$%&\'()*+,-./:;<=>?@[\\]^_`{|}~';
}

/** The sign-in form; it records the keys its password field sees go down. */
function formHtml(): string {
  return `<!doctype html><html><body style="margin:0">
<form onsubmit="return false" style="padding:40px">
<input id="user" name="user" autocomplete="username" style="display:block;width:300px;height:30px">
<input id="pw" type="password" name="password" autocomplete="current-password"
  style="display:block;width:300px;height:30px;margin-top:20px">
</form>
<script>
window.keysDown = [];
document.getElementById('pw').addEventListener('keydown', e => { window.keysDown.push(e.key); });
</script></body></html>`;
}

/** Fixture server: `/` is the form; `/framed?child=<origin>` frames it. */
async function startFixture(): Promise<{ server: Server; port: number }> {
  const server = createServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://fixture');
    let body: string;
    if (url.pathname === '/framed') {
      const child = url.searchParams.get('child') ?? '';
      body = `<!doctype html><html><body style="margin:0">
<iframe id="signin" src="${child}/" style="border:0;width:600px;height:300px;margin:0"></iframe>
</body></html>`;
    } else {
      body = formHtml();
    }
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' }).end(body);
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', () => resolve()));
  const address = server.address();
  if (address === null || typeof address === 'string') throw new Error('no fixture address');
  return { server, port: address.port };
}

/**
 * Electron's `webContents`, as far as the view uses it, over a real CDP
 * session: commands run in Chromium and its events reach the view.
 */
class CdpWebContents extends EventEmitter {
  private attached = false;
  readonly debugger: EventEmitter & {
    isAttached(): boolean;
    attach(): void;
    detach(): void;
    sendCommand(method: string, params?: Record<string, unknown>): Promise<unknown>;
  };

  constructor(
    private readonly cdp: CDPSession,
    log: (line: string) => void,
    onInsertText: (text: string) => void,
  ) {
    super();
    const dbg = new EventEmitter();
    cdp.on('Page.screencastFrame', params =>
      dbg.emit('message', {}, 'Page.screencastFrame', params),
    );
    this.debugger = Object.assign(dbg, {
      isAttached: () => this.attached,
      attach: () => {
        this.attached = true;
      },
      detach: () => {
        this.attached = false;
      },
      sendCommand: async (method: string, params?: Record<string, unknown>) => {
        if (method.startsWith('Input.')) log(`${method} ${JSON.stringify(params)}`);
        if (method === 'Input.insertText') onInsertText(String(params?.text ?? ''));
        // The CDPSession typing names every protocol method; the view's are
        // a subset, passed through as they are.
        return (this.cdp.send as (m: string, p?: unknown) => Promise<unknown>)(method, params);
      },
    });
  }
  isDestroyed(): boolean {
    return false;
  }
  isOffscreen(): boolean {
    return false;
  }
  async capturePage(): Promise<null> {
    return null;
  }
  getOwnerBrowserWindow(): { getContentSize(): number[] } {
    return { getContentSize: () => [VIEWPORT.width, VIEWPORT.height] };
  }
}

interface Rig {
  viewer: Page;
  target: Page;
  clickField(selector: string): Promise<void>;
  value(selector: string): Promise<string>;
  keysDown(): Promise<string[]>;
  /** The text of every `Input.insertText` the view sent, in order. */
  inserted: string[];
  log(line: string): void;
  logPath: string;
  close(): Promise<void>;
}

async function rig(framed: boolean): Promise<Rig> {
  const logPath = test.info().outputPath('remote-view-input.log');
  const log = (line: string): void => appendFileSync(logPath, `${line}\n`);
  const inserted: string[] = [];
  const { server, port } = await startFixture();
  const browser = await launchTestBrowser();
  const targetContext = await browser.newContext({ viewport: VIEWPORT });
  const target = await targetContext.newPage();
  // 127.0.0.1 and localhost are different sites: the iframe is cross-site.
  const pageUrl = framed
    ? `http://127.0.0.1:${port}/framed?child=${encodeURIComponent(`http://localhost:${port}`)}`
    : `http://127.0.0.1:${port}/`;
  await target.goto(pageUrl);
  const frame = () =>
    framed ? target.frames().find(f => f.url().startsWith(`http://localhost:${port}`))! : target;
  await expect.poll(() => (framed ? target.frames().length : 1)).toBe(framed ? 2 : 1);
  log(`page under handoff: ${pageUrl}`);

  const cdp = await targetContext.newCDPSession(target);
  const view = new RemoteViewServer({
    webContents: new CdpWebContents(cdp, log, text =>
      inserted.push(text),
    ) as unknown as WebContents,
    title: 'Sign in',
    onEvent: event => log(`view event: ${event}`),
  });
  const viewUrl = await view.start();
  const viewerContext = await browser.newContext({ viewport: { width: 1000, height: 800 } });
  await viewerContext.grantPermissions(['clipboard-read', 'clipboard-write'], {
    origin: new URL(viewUrl).origin,
  });
  const viewer = await viewerContext.newPage();
  viewer.on('console', message => log(`viewer console: ${message.text()}`));
  await viewer.goto(viewUrl);
  // The first frame sizes the canvas to the page's viewport.
  await expect
    .poll(() => viewer.evaluate(() => (document.getElementById('view') as HTMLCanvasElement).width))
    .toBeGreaterThan(1);

  return {
    viewer,
    target,
    logPath,
    log,
    inserted,
    async clickField(selector: string) {
      // The field's centre in page CSS pixels (an iframe's offset included),
      // mapped onto the canvas the way the person sees it.
      const box = await frame().locator(selector).boundingBox();
      if (box === null) throw new Error(`${selector} has no box`);
      const canvas = await viewer.locator('#view').boundingBox();
      if (canvas === null) throw new Error('the canvas has no box');
      const x = canvas.x + ((box.x + box.width / 2) * canvas.width) / VIEWPORT.width;
      const y = canvas.y + ((box.y + box.height / 2) * canvas.height) / VIEWPORT.height;
      await viewer.mouse.click(x, y);
      await expect
        .poll(() =>
          frame().evaluate(sel => document.activeElement?.matches(sel) ?? false, selector),
        )
        .toBe(true);
    },
    value: (selector: string) => frame().locator(selector).inputValue(),
    keysDown: () => frame().evaluate(() => (window as unknown as { keysDown: string[] }).keysDown),
    async close() {
      view.stop();
      await browser.close();
      await new Promise<void>(resolve => server.close(() => resolve()));
    },
  };
}

/** Run `body`; on failure, name the log (its size) instead of dumping it. */
async function withRig(framed: boolean, body: (r: Rig) => Promise<void>): Promise<void> {
  const r = await rig(framed);
  try {
    await body(r);
  } catch (error) {
    const { statSync } = await import('fs');
    let size = 0;
    try {
      size = statSync(r.logPath).size;
    } catch {
      // no log written
    }
    throw new Error(`${(error as Error).message}\nlog: ${r.logPath} (${size} bytes)`);
  } finally {
    await r.close();
  }
}

for (const framed of [false, true]) {
  const where = framed ? 'in a cross-site iframe' : 'in the page';
  test.describe(`remote view text input, password field ${where}`, () => {
    test('a long password pasted with the paste shortcut lands in the field exactly', async () => {
      await withRig(framed, async r => {
        const password = dummyPassword(160);
        r.log(`password length: ${password.length}`);
        await r.clickField('#pw');
        await r.viewer.evaluate(text => navigator.clipboard.writeText(text), password);
        await r.viewer.keyboard.press('ControlOrMeta+V');
        await expect.poll(() => r.value('#pw'), { timeout: 5000 }).toBe(password);
        // The shortcut's V never reaches the page as a key of its own (the
        // modifier's own key down may).
        const keys = await r.keysDown();
        expect(keys.filter(key => key !== 'Meta' && key !== 'Control')).toEqual([]);
      });
    });

    test('a password typed key by key lands in the field exactly', async () => {
      await withRig(framed, async r => {
        const typed = dummyPassword(48);
        await r.clickField('#pw');
        await r.viewer.keyboard.type(typed);
        await expect.poll(() => r.value('#pw'), { timeout: 5000 }).toBe(typed);
        // The page sees each character's key go down, as when a person types.
        expect((await r.keysDown()).join('')).toBe(typed);
        // Backspace still edits.
        await r.viewer.keyboard.press('Backspace');
        await expect.poll(() => r.value('#pw'), { timeout: 5000 }).toBe(typed.slice(0, -1));
        // A symbol composed with Option (macOS) or AltGr (Ctrl+Alt
        // elsewhere), as many keyboard layouts type @, [ or |, still types.
        await r.viewer.keyboard.down('Alt');
        await r.viewer.keyboard.press('@');
        await r.viewer.keyboard.up('Alt');
        await r.viewer.keyboard.down('Control');
        await r.viewer.keyboard.down('Alt');
        await r.viewer.keyboard.press('|');
        await r.viewer.keyboard.up('Alt');
        await r.viewer.keyboard.up('Control');
        await expect.poll(() => r.value('#pw'), { timeout: 5000 }).toBe(`${typed.slice(0, -1)}@|`);
      });
    });
  });
}

test.describe('remote view text input, a paste longer than one message', () => {
  test('is sent in pieces that keep surrogate pairs whole and lands exactly', async () => {
    await withRig(false, async r => {
      // 6000 code points, 9000 UTF-16 units: ASCII, two-unit emoji (a
      // surrogate pair each) and a BMP letter, so a piece boundary falls
      // inside the pairs' run wherever it is drawn. One message carries at
      // most 4096 units; the old control page cut the paste there.
      const text = 'a😀é'.repeat(2000);
      expect(Array.from(text).length).toBe(6000);
      await r.clickField('#user');
      await r.viewer.evaluate(t => navigator.clipboard.writeText(t), text);
      await r.viewer.keyboard.press('ControlOrMeta+V');
      await expect.poll(() => r.value('#user'), { timeout: 10000 }).toBe(text);
      expect(r.inserted.length).toBeGreaterThan(1);
      expect(r.inserted.join('')).toBe(text);
      for (const piece of r.inserted) {
        expect(piece.length).toBeLessThanOrEqual(4096);
        // No piece starts with a low surrogate or ends with a high one.
        expect(/^[\uDC00-\uDFFF]|[\uD800-\uDBFF]$/.test(piece)).toBe(false);
      }
    });
  });
});
