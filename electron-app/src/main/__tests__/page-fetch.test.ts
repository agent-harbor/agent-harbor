/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the validation of a script's `browser.fetch` init
 * (`browser-automation/page-fetch.ts`): the method the site modes are
 * checked against is the method the page sends, whatever the script put in
 * the init. No mocks: the module is pure, and the page script it builds is
 * run here against a recording `fetch`.
 */

import { test, expect } from '@playwright/test';
import {
  PageFetchInitError,
  pageFetchScript,
  validatePageFetchInit,
} from '../browser-automation/page-fetch';

/** Run `script` (a page script) with `fetch` replaced by a recorder. */
async function runPageScript(
  script: string,
): Promise<{ url: unknown; init: Record<string, unknown> }> {
  let seen: { url: unknown; init: Record<string, unknown> } | undefined;
  const fakeFetch = async (url: unknown, init: Record<string, unknown>) => {
    seen = { url, init };
    return { status: 200, headers: new Map<string, string>(), text: async () => 'ok' };
  };
  // The page script calls the global `fetch`; give it the recorder.
  const run = new Function('fetch', `return ${script};`) as (
    f: typeof fakeFetch,
  ) => Promise<unknown>;
  await run(fakeFetch);
  if (!seen) throw new Error('the page script did not call fetch');
  return seen;
}

test.describe('browser.fetch init', () => {
  test('a __proto__ key cannot turn a checked GET into a POST', async () => {
    // What a script gets from JSON.parse, and what crosses from the script
    // sandbox as JSON: an own "__proto__" property.
    const raw = JSON.parse('{"__proto__":{"method":"POST","body":"x"}}');
    expect(Object.prototype.hasOwnProperty.call(raw, '__proto__')).toBe(true);
    expect(() => validatePageFetchInit(raw)).toThrow(PageFetchInitError);
    expect(() => validatePageFetchInit(raw)).toThrow(/__proto__/);

    // The defect it closes: embedded as object-literal source, the same key
    // sets the literal's prototype, so the page would read `method` POST.
    const literal = new Function(`return ${JSON.stringify(raw)};`)() as { method?: string };
    expect(literal.method).toBe('POST');
  });

  test('the page receives the validated init as data, with the checked method', async () => {
    const request = validatePageFetchInit({ method: 'GET', headers: { Accept: 'text/html' } });
    expect(Object.getPrototypeOf(request.init)).toBeNull();
    expect(request.methods).toEqual(['GET']);
    const script = pageFetchScript('https://ro.localhost/x', request, false);
    expect(script).not.toContain('__proto__');
    const seen = await runPageScript(script);
    expect(seen.url).toBe('https://ro.localhost/x');
    expect(seen.init.method).toBe('GET');
    expect(seen.init.headers).toEqual([['Accept', 'text/html']]);
    expect(Object.keys(seen.init).sort()).toEqual(['headers', 'method']);
  });

  test('no init is a GET', () => {
    expect(validatePageFetchInit(undefined).methods).toEqual(['GET']);
    expect(validatePageFetchInit(null).init.method).toBe('GET');
    expect(validatePageFetchInit({}).methods).toEqual(['GET']);
  });

  test('a POST stays a POST, and its body is kept', async () => {
    const request = validatePageFetchInit({ method: 'post', body: 'x=1' });
    expect(request.methods).toEqual(['post']);
    const seen = await runPageScript(pageFetchScript('https://a.localhost/', request, true));
    expect(seen.init.method).toBe('post');
    expect(seen.init.body).toBe('x=1');
  });

  test('a method-override header is checked as a method too', () => {
    const request = validatePageFetchInit({
      method: 'GET',
      headers: [['X-HTTP-Method-Override', 'DELETE']],
    });
    expect(request.methods).toEqual(['GET', 'DELETE']);
  });

  test('anything but plain known members of their types is refused', () => {
    const refused: unknown[] = [
      'GET',
      [],
      new Date(),
      { method: ['POST'] },
      { method: { toString: () => 'POST' } },
      { method: 'PO ST' },
      { constructor: { method: 'POST' } },
      { signal: {} },
      { window: null },
      { priority: 'high' },
      { body: { size: 1 } },
      { headers: 'Accept: x' },
      { headers: [['Accept']] },
      { headers: { Accept: 1 } },
      { headers: { 'bad name': 'x' } },
      { mode: 'navigate' },
      { credentials: 'all' },
      { keepalive: 'yes' },
      Object.create({ method: 'POST' }),
    ];
    for (const raw of refused) {
      expect(() => validatePageFetchInit(raw), JSON.stringify(raw) ?? String(raw)).toThrow(
        PageFetchInitError,
      );
    }
    const accessor = {};
    Object.defineProperty(accessor, 'method', { get: () => 'POST', enumerable: true });
    expect(() => validatePageFetchInit(accessor)).toThrow(PageFetchInitError);
    const symbolKeyed = { [Symbol('method')]: 'POST' };
    expect(() => validatePageFetchInit(symbolKeyed)).toThrow(PageFetchInitError);
    const tooMany = { headers: Array.from({ length: 101 }, (_, i) => [`h${i}`, 'v']) };
    expect(() => validatePageFetchInit(tooMany)).toThrow(PageFetchInitError);
  });

  test('the supported members are carried over', async () => {
    const request = validatePageFetchInit({
      method: 'GET',
      mode: 'cors',
      credentials: 'include',
      cache: 'no-store',
      redirect: 'manual',
      referrer: '',
      referrerPolicy: 'no-referrer',
      integrity: '',
      keepalive: false,
      body: null,
    });
    const seen = await runPageScript(pageFetchScript('https://a.localhost/', request, false));
    expect(seen.init).toEqual({
      method: 'GET',
      mode: 'cors',
      credentials: 'include',
      cache: 'no-store',
      redirect: 'manual',
      referrer: '',
      referrerPolicy: 'no-referrer',
      integrity: '',
      keepalive: false,
    });
  });
});
