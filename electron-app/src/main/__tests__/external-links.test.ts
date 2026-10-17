/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for routing main-window links to the system browser
 * (`external-links.ts`).
 *
 * Mock justification: `shell.openExternal` is replaced by a recorder because
 * the real one would launch the user's browser from the test run, and
 * `WebContents` by a one-method fake because the handler logic does not
 * depend on Electron and the tests run under plain Node.
 */

import { test, expect } from '@playwright/test';
import {
  externalLinkTarget,
  routeWindowOpensToBrowser,
  type WindowOpenHost,
} from '../external-links';

test.describe('externalLinkTarget', () => {
  test('accepts absolute http and https URLs', () => {
    expect(externalLinkTarget('https://example.com/a?b=1#c')).toBe('https://example.com/a?b=1#c');
    expect(externalLinkTarget('http://example.com')).toBe('http://example.com/');
  });

  test('rejects other schemes', () => {
    for (const url of [
      'file:///etc/passwd',
      'javascript:alert(1)',
      'smb://host/share',
      'mailto:a@example.com',
      'data:text/html,hi',
      'vscode://file/x',
    ]) {
      expect(externalLinkTarget(url), url).toBeNull();
    }
  });

  test('rejects relative and malformed URLs', () => {
    expect(externalLinkTarget('/tasks/1')).toBeNull();
    expect(externalLinkTarget('')).toBeNull();
    expect(externalLinkTarget('not a url')).toBeNull();
  });

  test('rejects URLs with embedded credentials', () => {
    expect(externalLinkTarget('https://trusted.example@evil.example/')).toBeNull();
    expect(externalLinkTarget('https://u:p@example.com/')).toBeNull();
  });
});

test.describe('routeWindowOpensToBrowser', () => {
  function install(
    openExternal: (url: string) => Promise<void>,
    onError?: (url: string, e: unknown) => void,
  ) {
    let handler: ((details: { url: string }) => { action: 'deny' }) | undefined;
    const host: WindowOpenHost = {
      setWindowOpenHandler: h => {
        handler = h;
      },
    };
    routeWindowOpensToBrowser(host, openExternal, onError);
    if (!handler) throw new Error('handler not installed');
    return handler;
  }

  test('opens http(s) links externally and never creates a window', () => {
    const opened: string[] = [];
    const handler = install(async url => {
      opened.push(url);
    });
    expect(handler({ url: 'https://example.com/cite' })).toEqual({ action: 'deny' });
    expect(opened).toEqual(['https://example.com/cite']);
  });

  test('denies other schemes without opening anything', () => {
    const opened: string[] = [];
    const handler = install(async url => {
      opened.push(url);
    });
    expect(handler({ url: 'file:///Applications/Calculator.app' })).toEqual({ action: 'deny' });
    expect(opened).toEqual([]);
  });

  test('reports openExternal failures instead of throwing', async () => {
    const errors: string[] = [];
    const handler = install(
      () => Promise.reject(new Error('no browser')),
      url => errors.push(url),
    );
    expect(handler({ url: 'https://example.com/' })).toEqual({ action: 'deny' });
    await new Promise(resolve => setImmediate(resolve));
    expect(errors).toEqual(['https://example.com/']);
  });
});
