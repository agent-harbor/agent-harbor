/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the side channels of an agent-driven page
 * (`browser-automation/side-channels.ts`): the tunnel tickets a session's
 * request gate issues, a running site pack's confinement of the tunnels,
 * the WebRTC policy, and the Chromium switches.
 */

import { test, expect } from '@playwright/test';
import {
  AGENT_WEBRTC_IP_HANDLING_POLICY,
  AUTOMATION_BLINK_SETTINGS,
  TUNNEL_TICKET_TTL_MS,
  TunnelTickets,
  automationSideChannelSwitches,
  packTunnelRefusal,
  sessionTunnelRefusal,
  tunnelKey,
  tunnelKeyForUrl,
} from '../browser-automation/side-channels';
import { parseSitePolicy, sitePackPolicy } from '../browser-automation/site-modes';

test.describe('tunnel keys', () => {
  test('a web URL keys its host and port, the default port by scheme', () => {
    expect(tunnelKeyForUrl('https://Shop.Example/a?b')).toBe('shop.example:443');
    expect(tunnelKeyForUrl('http://shop.example/')).toBe('shop.example:80');
    expect(tunnelKeyForUrl('wss://shop.example/live')).toBe('shop.example:443');
    expect(tunnelKeyForUrl('ws://shop.example:8080/live')).toBe('shop.example:8080');
    expect(tunnelKeyForUrl('https://[::1]:8443/')).toBe('::1:8443');
    expect(tunnelKeyForUrl('https://bücher.example/')).toBe('xn--bcher-kva.example:443');
  });

  test('anything but a web URL has no key', () => {
    expect(tunnelKeyForUrl('file:///etc/passwd')).toBeNull();
    expect(tunnelKeyForUrl('data:text/html,x')).toBeNull();
    expect(tunnelKeyForUrl('about:blank')).toBeNull();
    expect(tunnelKeyForUrl('not a url')).toBeNull();
  });

  test('a CONNECT target keys the same way as the URL it came from', () => {
    expect(tunnelKey('[::1]', 8443)).toBe(tunnelKeyForUrl('https://[::1]:8443/'));
    expect(tunnelKey('::1', 8443)).toBe(tunnelKeyForUrl('https://[::1]:8443/'));
    expect(tunnelKey('Shop.Example', 443)).toBe(tunnelKeyForUrl('https://shop.example/'));
  });
});

test.describe('tunnel tickets', () => {
  test('a tunnel is admitted only to a host and port an admitted request named', () => {
    const tickets = new TunnelTickets();
    expect(tickets.admits('shop.example', 443)).toBe(false);
    expect(tickets.tunnelRefusal('shop.example', 443)).toContain('no web request');
    tickets.issue('https://shop.example/cart');
    expect(tickets.admits('shop.example', 443)).toBe(true);
    expect(tickets.tunnelRefusal('shop.example', 443)).toBeNull();
    // Another port, or another host, is a connection no request opened:
    // a page's WebRTC naming a TURN server there.
    expect(tickets.admits('shop.example', 3478)).toBe(false);
    expect(tickets.admits('stun.example', 443)).toBe(false);
    tickets.issue('ws://127.0.0.1:9000/live');
    expect(tickets.admits('127.0.0.1', 9000)).toBe(true);
  });

  test('a ticket expires, every admitted request renews it, and clear() forgets all', () => {
    let now = 1_000;
    const tickets = new TunnelTickets(TUNNEL_TICKET_TTL_MS, () => now);
    tickets.issue('https://shop.example/');
    now += TUNNEL_TICKET_TTL_MS;
    expect(tickets.admits('shop.example', 443)).toBe(true);
    now += 1;
    expect(tickets.admits('shop.example', 443)).toBe(false);
    tickets.issue('https://shop.example/again');
    expect(tickets.admits('shop.example', 443)).toBe(true);
    tickets.clear();
    expect(tickets.admits('shop.example', 443)).toBe(false);
  });

  test('a request of another scheme issues nothing, and stale tickets are pruned', () => {
    let now = 0;
    const tickets = new TunnelTickets(10, () => now);
    tickets.issue('file:///etc/passwd');
    expect(tickets.admits('', 0)).toBe(false);
    for (let i = 0; i < 1100; i += 1) tickets.issue(`https://host-${i}.example/`);
    now = 100;
    tickets.issue('https://fresh.example/');
    expect(tickets.admits('fresh.example', 443)).toBe(true);
    expect(tickets.admits('host-0.example', 443)).toBe(false);
  });
});

test.describe("a site pack's tunnels", () => {
  const pack = sitePackPolicy(
    parseSitePolicy({
      default: 'agent',
      sites: [
        { site: 'pay.shop.example', mode: 'operator-only' },
        { site: 'elsewhere.example', mode: 'agent' },
      ],
    }),
    { name: 'tools/shop', domains: ['shop.example', '127.0.0.2'], defaultMode: 'agent' },
  );

  test('no pack running refuses nothing here', () => {
    expect(packTunnelRefusal(undefined, 'anywhere.example', 443)).toBeNull();
    const profileOnly = parseSitePolicy({ default: 'operator-only', sites: [] });
    expect(packTunnelRefusal(profileOnly, 'anywhere.example', 443)).toBeNull();
  });

  test('a declared domain, its subdomains and a declared address are inside, on any port', () => {
    expect(packTunnelRefusal(pack, 'shop.example', 443)).toBeNull();
    expect(packTunnelRefusal(pack, 'cdn.shop.example', 8443)).toBeNull();
    // Operator-only inside the pack is still inside: the request gate
    // refuses its requests, so it never gets a ticket.
    expect(packTunnelRefusal(pack, 'pay.shop.example', 443)).toBeNull();
    expect(packTunnelRefusal(pack, '127.0.0.2', 3478)).toBeNull();
  });

  test('every other host is outside, whatever the profile allows', () => {
    for (const host of ['elsewhere.example', '127.0.0.1', '::1', '[::1]', 'notshop.example']) {
      const refusal = packTunnelRefusal(pack, host, 443);
      expect(refusal, host).toContain('outside the domains site pack tools/shop declares');
    }
  });

  test("a ticket does not open a tunnel outside a running pack's domains", () => {
    const tickets = new TunnelTickets();
    // Another instance on the session made an admitted request: a ticket.
    tickets.issue('http://127.0.0.1:3478/');
    tickets.issue('https://shop.example/');
    expect(sessionTunnelRefusal(tickets, undefined, '127.0.0.1', 3478)).toBeNull();
    expect(sessionTunnelRefusal(tickets, pack, '127.0.0.1', 3478)).toContain('outside the domains');
    // Inside the pack a ticket is still needed.
    expect(sessionTunnelRefusal(tickets, pack, 'shop.example', 443)).toBeNull();
    expect(sessionTunnelRefusal(tickets, pack, 'shop.example', 3478)).toContain('no web request');
  });
});

test.describe('engine settings', () => {
  test('WebRTC sends no UDP that does not go through a proxy', () => {
    expect(AGENT_WEBRTC_IP_HANDLING_POLICY).toBe('disable_non_proxied_udp');
  });

  test('the automation host turns DNS prefetch off', () => {
    expect(AUTOMATION_BLINK_SETTINGS).toBe('dnsPrefetchingEnabled=false');
    expect(automationSideChannelSwitches()).toEqual([
      ['blink-settings', 'dnsPrefetchingEnabled=false'],
    ]);
  });
});
