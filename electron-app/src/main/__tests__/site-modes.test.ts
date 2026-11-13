/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the Electron host's per-site mode enforcement rules
 * (`browser-automation/site-modes.ts`, BRW-AREQ3).
 *
 * The cases come from tests/fixtures/browser-site-modes/vectors.json, which
 * the Rust parser and matcher (`crates/agent-browser-profiles/src/site_modes.rs`)
 * also run, so the host enforces exactly what the CLI validated. No mocks:
 * the module is pure.
 */

import { test, expect } from '@playwright/test';
import { readFileSync } from 'fs';
import { fileURLToPath } from 'url';
import {
  describeSiteModeRefusal,
  isUnrestrictedSitePolicy,
  normalizedUrlHost,
  parseSitePolicy,
  siteModeForUrl,
  siteModePermitsMethod,
  siteModeRefusal,
  SitePolicyError,
} from '../browser-automation/site-modes';

interface Vectors {
  policies: Record<string, { config: unknown; normalized: unknown }>;
  cases: { policy: string; url: string; mode: string | null; site: string | null }[];
  requests: { policy: string; url: string; method: string; allowed: boolean }[];
  invalid_wire: { policy: unknown; error_contains: string }[];
}

const vectors = JSON.parse(
  readFileSync(
    fileURLToPath(
      new URL('../../../../tests/fixtures/browser-site-modes/vectors.json', import.meta.url),
    ),
    'utf8',
  ),
) as Vectors;

function policy(name: string) {
  return parseSitePolicy(vectors.policies[name].normalized);
}

test.describe('site modes: shared vectors', () => {
  test('every normalized policy parses back to itself', () => {
    const names = Object.keys(vectors.policies);
    expect(names.length).toBeGreaterThan(0);
    for (const name of names) {
      expect(policy(name), name).toEqual(vectors.policies[name].normalized);
    }
  });

  test('mode cases', () => {
    expect(vectors.cases.length).toBeGreaterThan(10);
    for (const c of vectors.cases) {
      const matched = siteModeForUrl(policy(c.policy), c.url);
      expect(matched?.mode ?? null, `mode for ${c.url}`).toBe(c.mode);
      expect(matched?.site ?? null, `site for ${c.url}`).toBe(c.site);
    }
  });

  test('request decisions', () => {
    for (const r of vectors.requests) {
      const refusal = siteModeRefusal(policy(r.policy), r.url, r.method);
      expect(refusal === null, `${r.method} ${r.url}`).toBe(r.allowed);
    }
  });

  test('malformed or unnormalized wire policies are rejected', () => {
    for (const c of vectors.invalid_wire) {
      expect(() => parseSitePolicy(c.policy), JSON.stringify(c.policy)).toThrow(SitePolicyError);
      try {
        parseSitePolicy(c.policy);
      } catch (error) {
        expect((error as Error).message, JSON.stringify(c.policy)).toContain(c.error_contains);
      }
    }
  });
});

test.describe('site modes: host behaviour', () => {
  test('no policy refuses nothing', () => {
    expect(siteModeRefusal(undefined, 'https://shop.example/', 'POST')).toBeNull();
  });

  test('refusal carries the request, the mode and the matching rule', () => {
    const refusal = siteModeRefusal(policy('mixed'), 'https://www.shop.example/cart', 'post');
    expect(refusal).toEqual({
      url: 'https://www.shop.example/cart',
      method: 'POST',
      mode: 'read-only',
      site: 'shop.example',
      host: 'www.shop.example',
    });
    expect(describeSiteModeRefusal(refusal!)).toContain('site shop.example is read-only');
    const byDefault = siteModeRefusal(policy('read_only_by_default'), 'https://a.test/x', 'PUT');
    expect(byDefault?.site).toBeNull();
    expect(describeSiteModeRefusal(byDefault!)).toContain("profile's default site mode");
    const operatorOnly = siteModeRefusal(policy('mixed'), 'https://auction.example.net/', 'GET');
    expect(describeSiteModeRefusal(operatorOnly!)).toContain('agents may not load it');
  });

  test('an unmatchable network host fails closed and says why', () => {
    const refusal = siteModeRefusal(policy('mixed'), 'https://.auction.example.net/x', 'GET');
    expect(refusal).toMatchObject({
      mode: 'operator-only',
      site: null,
      host: '.auction.example.net',
      unmatchableHost: true,
    });
    expect(describeSiteModeRefusal(refusal!)).toContain('cannot be matched');
    // A matched host never carries the marker.
    expect(
      siteModeRefusal(policy('mixed'), 'https://auction.example.net/', 'GET'),
    ).not.toHaveProperty('unmatchableHost');
  });

  test('an IPv4-mapped IPv6 host is its IPv4 address', () => {
    expect(normalizedUrlHost('http://[::ffff:127.0.0.1]:8080/')).toBe('127.0.0.1');
    expect(normalizedUrlHost('http://[::ffff:7f00:1]/')).toBe('127.0.0.1');
    expect(normalizedUrlHost('http://[::1]/')).toBe('[::1]');
    expect(normalizedUrlHost('http://[::ffff:1:2:3]/')).toBe('[::ffff:1:2:3]');
  });

  test('hosts without a network host are never governed', () => {
    for (const url of [
      'about:blank',
      'data:text/html,x',
      'blob:https://shop.example/0b1c',
      'file:///etc/hosts',
      'chrome-error://chromewebdata/',
      'not a url',
    ]) {
      expect(normalizedUrlHost(url), url).toBeNull();
    }
  });

  test('safe methods per RFC 9110', () => {
    for (const method of ['GET', 'get', 'HEAD', 'OPTIONS', 'TRACE']) {
      expect(siteModePermitsMethod('read-only', method), method).toBe(true);
    }
    for (const method of ['POST', 'PUT', 'PATCH', 'DELETE', 'CONNECT', '']) {
      expect(siteModePermitsMethod('read-only', method), method).toBe(false);
    }
    expect(siteModePermitsMethod('operator-only', 'GET')).toBe(false);
    expect(siteModePermitsMethod('agent', 'DELETE')).toBe(true);
  });

  test('unrestricted only when every mode is agent', () => {
    expect(isUnrestrictedSitePolicy(policy('empty_object'))).toBe(true);
    expect(isUnrestrictedSitePolicy(policy('mixed'))).toBe(false);
    expect(isUnrestrictedSitePolicy(policy('read_only_by_default'))).toBe(false);
  });
});
