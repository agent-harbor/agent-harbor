/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the side channels of an agent-driven page
 * (`browser-automation/side-channels.ts`): the tunnel tickets a session's
 * request gate issues, the WebRTC policy, and the Chromium switches.
 */

import { test, expect } from '@playwright/test';
import {
  AGENT_WEBRTC_IP_HANDLING_POLICY,
  AUTOMATION_BLINK_SETTINGS,
  TUNNEL_TICKET_TTL_MS,
  TunnelTickets,
  automationSideChannelSwitches,
  tunnelKey,
  tunnelKeyForUrl,
} from '../browser-automation/side-channels';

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
