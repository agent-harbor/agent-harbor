/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The main window's loading page (DAPP-AREQ2): its HTML, its status line and
 * the script that updates it. The module is pure, so it is tested directly;
 * that the window shows it at once is `tests/startup-timing.spec.ts`.
 */

import { test, expect } from '@playwright/test';
import { Script, createContext } from 'vm';
import {
  htmlDataUrl,
  LOADING_PAGE_BACKGROUND,
  LOADING_STATUS_ELEMENT_ID,
  LOADING_STATUS_STARTING,
  loadingPageHtml,
  loadingPageUrl,
  loadingStatusScript,
  logoMarkSvg,
} from '../loading-page';
import { AH_LOGO_DOTS } from '../tray-activity';

test.describe('loading page', () => {
  test('draws the mark, the name and the starting status on the WebUI page colour', () => {
    const html = loadingPageHtml('Agent Harbor');
    expect(html).toContain(`background: ${LOADING_PAGE_BACKGROUND}`);
    // Graphite's page, what `system` shows on a dark OS (Themes.md THM-5a).
    expect(LOADING_PAGE_BACKGROUND).toBe('#181818');
    expect(html).toContain('>Agent Harbor</div>');
    expect(html).toContain(`id="${LOADING_STATUS_ELEMENT_ID}"`);
    expect(html).toContain(`>${LOADING_STATUS_STARTING}</div>`);
    expect(html.match(/<circle /g)).toHaveLength(AH_LOGO_DOTS.length);
  });

  test('has no script and a CSP that forbids one', () => {
    const html = loadingPageHtml('Agent Harbor');
    expect(html).not.toMatch(/<script/i);
    expect(html).toContain("default-src 'none'; style-src 'unsafe-inline'");
  });

  test('escapes the name and the status', () => {
    const html = loadingPageHtml('<b>x</b>', 'a & "b"');
    expect(html).toContain('&lt;b&gt;x&lt;/b&gt;');
    expect(html).toContain('a &amp; &quot;b&quot;');
    expect(html).not.toContain('<b>x</b>');
  });

  test('is a data: URL that decodes to the page', () => {
    const url = loadingPageUrl('Agent Harbor');
    expect(url.startsWith('data:text/html;charset=utf-8,')).toBe(true);
    expect(decodeURIComponent(url.slice('data:text/html;charset=utf-8,'.length))).toBe(
      loadingPageHtml('Agent Harbor'),
    );
  });

  test('keeps every dot of the mark inside its box', () => {
    const size = 96;
    for (const match of logoMarkSvg(size).matchAll(/cx="([\d.]+)" cy="([\d.]+)" r="([\d.]+)"/g)) {
      const [cx, cy, r] = [Number(match[1]), Number(match[2]), Number(match[3])];
      expect(cx - r).toBeGreaterThanOrEqual(-0.01);
      expect(cy - r).toBeGreaterThanOrEqual(-0.01);
      expect(cx + r).toBeLessThanOrEqual(size + 0.01);
      expect(cy + r).toBeLessThanOrEqual(size + 0.01);
    }
  });

  test('the status script sets the line as text and does nothing on another page', () => {
    const element = { textContent: 'old' };
    const run = (status: string, found: boolean) => {
      const document = {
        getElementById: (id: string) =>
          found && id === LOADING_STATUS_ELEMENT_ID ? element : null,
      };
      new Script(loadingStatusScript(status)).runInContext(createContext({ document }));
    };
    const hostile = `"); globalThis.pwned = 1; ("</div><script>`;
    run(hostile, true);
    expect(element.textContent).toBe(hostile);
    run('Loading…', false);
    expect(element.textContent).toBe(hostile);
  });

  test('an HTML data URL keeps everything after a # (the error page lost its details to one)', () => {
    const html = '<p style="color: #ff716c">failed</p><pre>details</pre>';
    const url = new URL(htmlDataUrl(html));
    expect(url.hash).toBe('');
    expect(decodeURIComponent(url.href.slice('data:text/html;charset=utf-8,'.length))).toBe(html);
  });
});
