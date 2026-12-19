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
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'fs';
import { tmpdir } from 'os';
import { join } from 'path';
import { fileURLToPath } from 'url';
import {
  describeSiteModeRefusal,
  isUnrestrictedSitePolicy,
  loadProfileSitePolicy,
  MAX_PERSON_SIGN_IN_TIMEOUT_MS,
  MAX_SCRIPT_TIMEOUT_MS,
  maxScriptTimeoutMs,
  normalizedUrlHost,
  parsePersonSignInOption,
  parseSiteModesConfig,
  parseSitePolicy,
  personSignInSitePolicy,
  requestSitePolicy,
  siteModeForUrl,
  siteModePermitsMethod,
  siteModesAdmitLocalHost,
  SCRIPT_TIMEOUT_LIMIT_ENV,
  siteModeRefusal,
  SitePolicyError,
  agentSitePolicy,
  parseSitePackOption,
  sitePackPolicy,
  sitePoliciesEqual,
} from '../browser-automation/site-modes';

interface Vectors {
  policies: Record<string, { config: unknown; normalized: unknown }>;
  cases: { policy: string; url: string; mode: string | null; site: string | null }[];
  requests: { policy: string; url: string; method: string; allowed: boolean }[];
  invalid_wire: { policy: unknown; error_contains: string }[];
  invalid_configs: { config: unknown; error_contains: string }[];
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

  test("a rule's source is kept and compared, never matched on", () => {
    const withSource = policy('pack_rules');
    expect(withSource.sites[0].source).toBe('site-pack:auction-tools/auction');
    const without = {
      ...withSource,
      sites: withSource.sites.map(({ site, mode }) => ({ site, mode })),
    };
    expect(sitePoliciesEqual(withSource, withSource)).toBe(true);
    // ah browser sends the profile's normalized policy with sessionOpen; one
    // that dropped a source is not the profile's.
    expect(sitePoliciesEqual(withSource, without)).toBe(false);
    for (const url of ['https://auction.example/', 'https://www.auction.example/']) {
      expect(siteModeForUrl(withSource, url)?.mode).toBe(siteModeForUrl(without, url)?.mode);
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

test.describe('site modes: the operator configuration', () => {
  // The host reads metadata.json itself (loadProfileSitePolicy), so it
  // parses the operator's spellings exactly as the Rust parser does.
  test('every config normalizes to the same form as in Rust', () => {
    for (const [name, entry] of Object.entries(vectors.policies)) {
      expect(parseSiteModesConfig(entry.config), name).toEqual(entry.normalized);
    }
  });

  test('every invalid config is rejected with the same reason as in Rust', () => {
    expect(vectors.invalid_configs.length).toBeGreaterThan(10);
    for (const c of vectors.invalid_configs) {
      let message = '';
      try {
        parseSiteModesConfig(c.config);
      } catch (error) {
        expect(error, JSON.stringify(c.config)).toBeInstanceOf(SitePolicyError);
        message = (error as Error).message;
      }
      expect(message, JSON.stringify(c.config)).toContain(c.error_contains);
    }
  });

  test('a profile policy is read from metadata.json and fails closed', () => {
    const dir = mkdtempSync(join(tmpdir(), 'site-modes-profile-'));
    try {
      const metadata = join(dir, 'metadata.json');
      expect(loadProfileSitePolicy(dir)).toBeUndefined();
      writeFileSync(metadata, JSON.stringify({ profileName: 'p' }));
      expect(loadProfileSitePolicy(dir)).toBeUndefined();
      writeFileSync(
        metadata,
        JSON.stringify({ siteModes: { sites: [{ site: 'shop.example', mode: 'agent' }] } }),
      );
      expect(loadProfileSitePolicy(dir)).toBeUndefined();
      writeFileSync(
        metadata,
        JSON.stringify({
          siteModes: { sites: [{ site: 'Operator.Localhost.', mode: 'operator-only' }] },
        }),
      );
      expect(loadProfileSitePolicy(dir)).toEqual({
        default: 'agent',
        sites: [{ site: 'operator.localhost', mode: 'operator-only' }],
      });
      for (const [text, needle] of [
        [
          JSON.stringify({ siteModes: { sites: [{ site: 'a.example', mode: 'operator_only' }] } }),
          'siteModes.sites[0].mode',
        ],
        [JSON.stringify({ siteModes: null }), 'siteModes must be an object'],
        ['{not json', 'is not valid JSON'],
        ['[]', 'is not a JSON object'],
      ]) {
        writeFileSync(metadata, text);
        expect(() => loadProfileSitePolicy(dir), text).toThrow(SitePolicyError);
        expect(() => loadProfileSitePolicy(dir), text).toThrow(needle);
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

test.describe('site modes: host behaviour', () => {
  test('a read-only site refuses WebSockets; an agent site allows them', () => {
    const refusal = siteModeRefusal(policy('mixed'), 'wss://shop.example/live', 'GET');
    expect(refusal).toMatchObject({ mode: 'read-only', site: 'shop.example', method: 'GET' });
    expect(describeSiteModeRefusal(refusal!)).toContain('a WebSocket can write');
    expect(siteModeRefusal(policy('mixed'), 'wss://forum.shop.example/live', 'GET')).toBeNull();
    expect(siteModeRefusal(policy('mixed'), 'ws://other.example/live', 'GET')).toBeNull();
  });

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

  test('only an operator entry naming the host itself reaches local addresses', () => {
    // Browser-Command.md § "From inside a sandbox": a mode is a permission to
    // act on a site, not to reach this host's networks.
    const modes = parseSiteModesConfig({
      default: 'agent',
      sites: [
        { site: 'Corp.Example.', mode: 'agent' },
        { site: 'docs.example', mode: 'read-only' },
        { site: 'vault.corp.example', mode: 'operator-only' },
        { site: 'supplier.example', mode: 'agent', source: 'site-pack:example-extension/supplier' },
        { site: '10.0.0.5', mode: 'agent' },
        { site: '[fd00::5]', mode: 'read-only' },
      ],
    });
    const admits = (host: string): boolean => siteModesAdmitLocalHost(modes, host);
    // The host itself, spelled as a request may spell it.
    for (const host of ['corp.example', 'CORP.example', 'corp.example.', 'docs.example']) {
      expect(admits(host), host).toBe(true);
    }
    expect(admits('10.0.0.5')).toBe(true);
    expect(admits('::ffff:10.0.0.5')).toBe(true);
    expect(admits('fd00::5')).toBe(true);
    expect(admits('[fd00::5]')).toBe(true);
    // A subdomain keeps the entry's mode but not the exception.
    expect(siteModeForUrl(modes, 'https://a.corp.example/')?.mode).toBe('agent');
    for (const host of ['a.corp.example', 'b.a.corp.example', 'www.docs.example']) {
      expect(admits(host), host).toBe(false);
    }
    // An entry a site pack wrote keeps its mode but not the exception.
    expect(siteModeForUrl(modes, 'https://supplier.example/')?.mode).toBe('agent');
    expect(admits('supplier.example')).toBe(false);
    expect(admits('a.supplier.example')).toBe(false);
    // operator-only, the default, another address and a malformed host: none.
    for (const host of [
      'vault.corp.example',
      'other.example',
      '10.0.0.6',
      'fd00::6',
      '',
      'corp..example',
      'evil.example/@corp.example',
      'corp.example:80',
      'corp.example#x',
    ]) {
      expect(admits(host), host).toBe(false);
    }
    // No site modes at all admit nothing.
    expect(siteModesAdmitLocalHost(undefined, 'corp.example')).toBe(false);
  });

  test('unrestricted only when every mode is agent', () => {
    expect(isUnrestrictedSitePolicy(policy('empty_object'))).toBe(true);
    expect(isUnrestrictedSitePolicy(policy('mixed'))).toBe(false);
    expect(isUnrestrictedSitePolicy(policy('read_only_by_default'))).toBe(false);
  });
});

// The in-memory widening of `ah browser real-sites sign-in`
// (Browser-Command.md § The real-site suite, Consoles): only a read-only
// site the profile names, only for the requests of the instance's own
// windows, and only while it is set (a handoff of the sign-in run waits).
test.describe('site modes: the sign-in widening', () => {
  const configured = parseSitePolicy({
    default: 'read-only',
    sites: [
      { site: 'console.example', mode: 'read-only' },
      { site: 'billing.console.example', mode: 'read-only' },
      { site: 'bank.example', mode: 'operator-only' },
      { site: 'shop.example', mode: 'agent' },
    ],
  });
  const widened = personSignInSitePolicy(configured, 'console.example');
  const POST = (url: string) => siteModeRefusal(widened, url, 'POST');

  test('widens exactly the named read-only site', () => {
    expect(POST('https://console.example/login')).toBeNull();
    expect(POST('https://www.console.example/login')).toBeNull();
    // A subdomain with its own rule keeps it, and so does everything else.
    expect(POST('https://billing.console.example/pay')?.mode).toBe('read-only');
    expect(POST('https://other.example/')?.mode).toBe('read-only');
    expect(siteModeRefusal(widened, 'https://bank.example/', 'GET')?.mode).toBe('operator-only');
    // The configured policy itself is untouched.
    expect(siteModeRefusal(configured, 'https://console.example/login', 'POST')?.mode).toBe(
      'read-only',
    );
  });

  test('refuses anything but an explicit read-only rule', () => {
    for (const site of ['bank.example', 'shop.example', 'other.example', 'www.console.example']) {
      expect(() => personSignInSitePolicy(configured, site), site).toThrow(SitePolicyError);
    }
    for (const site of ['Console.Example', 'console.example.', '*.console.example', 7, null]) {
      expect(() => personSignInSitePolicy(configured, site), String(site)).toThrow(SitePolicyError);
    }
    expect(() => personSignInSitePolicy(undefined, 'console.example')).toThrow(SitePolicyError);
  });

  test('the option is a site only, and only on a run that can hand off', () => {
    const handoffs = ['requestHumanAttention'];
    expect(parsePersonSignInOption(undefined, [])).toBeUndefined();
    expect(parsePersonSignInOption({ site: 'console.example' }, handoffs)).toEqual({
      site: 'console.example',
    });
    for (const raw of [
      null,
      'console.example',
      ['console.example'],
      {},
      { site: 1 },
      { site: 'console.example', mode: 'agent' },
      { site: 'console.example', siteModes: { default: 'agent', sites: [] } },
    ]) {
      expect(() => parsePersonSignInOption(raw, handoffs), JSON.stringify(raw)).toThrow(
        SitePolicyError,
      );
    }
    expect(() => parsePersonSignInOption({ site: 'console.example' }, [])).toThrow(
      /requestHumanAttention/,
    );
  });

  test('only a sign-in run gets the longer limit, and the environment only lowers the general one', () => {
    expect(MAX_SCRIPT_TIMEOUT_MS).toBe(300_000);
    expect(MAX_PERSON_SIGN_IN_TIMEOUT_MS).toBe(3_600_000);
    expect(maxScriptTimeoutMs(false, {})).toBe(MAX_SCRIPT_TIMEOUT_MS);
    expect(maxScriptTimeoutMs(true, {})).toBe(MAX_PERSON_SIGN_IN_TIMEOUT_MS);
    // A test lowers the general limit; the sign-in's stays.
    const lowered = { [SCRIPT_TIMEOUT_LIMIT_ENV]: '20000' };
    expect(maxScriptTimeoutMs(false, lowered)).toBe(20_000);
    expect(maxScriptTimeoutMs(true, lowered)).toBe(MAX_PERSON_SIGN_IN_TIMEOUT_MS);
    // It never raises a limit, and a value that is not a positive integer
    // is ignored.
    for (const raw of ['300000', '3600000', '999999999', '0', '-5', '1e3', ' 20000', 'abc', '']) {
      expect(maxScriptTimeoutMs(false, { [SCRIPT_TIMEOUT_LIMIT_ENV]: raw }), raw).toBe(
        MAX_SCRIPT_TIMEOUT_MS,
      );
    }
  });

  test("only the instance's own windows get it, and only while it is set", () => {
    const instance = { sitePolicy: configured, personSignInPolicy: widened };
    expect(requestSitePolicy(instance, true)).toBe(widened);
    // A request no window of the instance owns (a service worker's).
    expect(requestSitePolicy(instance, false)).toBe(configured);
    // Before the handoff and after it settles.
    expect(requestSitePolicy({ sitePolicy: configured }, true)).toBe(configured);
  });
});

// ---------------------------------------------------------------------------
// Site packs (specs/Extensions.md § "Site packs", SITE-AREQ3 and SITE-AREQ4)
// ---------------------------------------------------------------------------

test('a site pack confines a run to its declared domains', () => {
  const policy = sitePackPolicy(undefined, {
    name: 'shop-tools/shop',
    domains: ['shop.example'],
    defaultMode: 'agent',
  });
  expect(siteModeRefusal(policy, 'https://shop.example/', 'POST')).toBeNull();
  expect(siteModeRefusal(policy, 'https://www.shop.example/', 'GET')).toBeNull();
  const outside = siteModeRefusal(policy, 'https://other.example/', 'GET');
  expect(outside).toMatchObject({
    mode: 'operator-only',
    reason: 'outside-pack-domains',
    pack: 'shop-tools/shop',
  });
  expect(describeSiteModeRefusal(outside!)).toContain('outside the domains site pack');
  // A look-alike host is outside; a host-less URL is not a network request.
  expect(siteModeRefusal(policy, 'https://evilshop.example/', 'GET')?.reason).toBe(
    'outside-pack-domains',
  );
  expect(siteModeRefusal(policy, 'about:blank', 'GET')).toBeNull();
  // A WebSocket is a request like any other: confined to the same domains.
  expect(siteModeRefusal(policy, 'wss://shop.example/live', 'GET')).toBeNull();
  expect(siteModeRefusal(policy, 'ws://other.example/live', 'GET')?.reason).toBe(
    'outside-pack-domains',
  );
  expect(siteModeRefusal(policy, 'https://shop..example/', 'GET')?.reason).toBe(
    'outside-pack-domains',
  );
});

test("a site pack never loosens the operator's modes, and its default mode is the starting point", () => {
  const profile = parseSitePolicy({
    default: 'agent',
    sites: [
      { site: 'shop.example', mode: 'read-only' },
      { site: 'pay.bank.example', mode: 'operator-only' },
    ],
  });
  // The operator's explicit rule wins over the pack's default.
  const shop = sitePackPolicy(profile, {
    name: 'p',
    domains: ['shop.example'],
    defaultMode: 'agent',
  });
  expect(siteModeRefusal(shop, 'https://shop.example/', 'POST')?.mode).toBe('read-only');
  // Without an operator rule the pack's default mode applies (SITE-AREQ4)...
  const bank = sitePackPolicy(profile, {
    name: 'p',
    domains: ['bank.example'],
    defaultMode: 'read-only',
  });
  expect(siteModeRefusal(bank, 'https://bank.example/', 'POST')?.mode).toBe('read-only');
  expect(siteModeRefusal(bank, 'https://bank.example/', 'GET')).toBeNull();
  // ...and a stricter rule for a subdomain inside the pack's domain holds.
  expect(siteModeRefusal(bank, 'https://pay.bank.example/', 'GET')?.mode).toBe('operator-only');
  expect(siteModeRefusal(bank, 'https://pay.bank.example/', 'GET')?.reason).toBeUndefined();
  // A restrictive profile default is not loosened by a permissive pack.
  const strict = sitePackPolicy(parseSitePolicy({ default: 'read-only', sites: [] }), {
    name: 'p',
    domains: ['shop.example'],
    defaultMode: 'agent',
  });
  expect(siteModeRefusal(strict, 'https://shop.example/', 'POST')?.mode).toBe('read-only');
});

test('a pack run decides every request of its instance', () => {
  const profile = parseSitePolicy({ default: 'agent', sites: [] });
  const pack = sitePackPolicy(profile, {
    name: 'p',
    domains: ['shop.example'],
    defaultMode: 'agent',
  });
  const signIn = parseSitePolicy({ default: 'agent', sites: [] });
  const instance = { sitePolicy: profile, personSignInPolicy: signIn, sitePackPolicy: pack };
  expect(requestSitePolicy(instance, true)).toBe(pack);
  expect(requestSitePolicy(instance, false)).toBe(pack);
  expect(agentSitePolicy(instance)).toBe(pack);
  expect(agentSitePolicy({ sitePolicy: profile })).toBe(profile);
});

test('options.sitePack is validated strictly', () => {
  expect(parseSitePackOption(undefined, false)).toBeUndefined();
  expect(
    parseSitePackOption(
      { name: 'x/y', domains: ['shop.example'], defaultMode: 'read-only' },
      false,
    ),
  ).toEqual({ name: 'x/y', domains: ['shop.example'], defaultMode: 'read-only' });
  const bad: unknown[] = [
    null,
    [],
    { name: 'x', domains: [], defaultMode: 'agent' },
    { name: 'x', domains: ['Shop.Example'], defaultMode: 'agent' },
    { name: 'x', domains: ['shop.example', 'shop.example'], defaultMode: 'agent' },
    { name: 'x', domains: ['https://shop.example/'], defaultMode: 'agent' },
    { name: '', domains: ['shop.example'], defaultMode: 'agent' },
    { name: 'x', domains: ['shop.example'], defaultMode: 'everything' },
    { name: 'x', domains: ['shop.example'], defaultMode: 'agent', extra: true },
  ];
  for (const raw of bad) {
    expect(() => parseSitePackOption(raw, false)).toThrow(SitePolicyError);
  }
  expect(() =>
    parseSitePackOption({ name: 'x', domains: ['shop.example'], defaultMode: 'agent' }, true),
  ).toThrow(SitePolicyError);
});
