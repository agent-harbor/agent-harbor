/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the refusal of the daemon's own ports to a browser the daemon
 * hosts for an agent session (`browser-automation/daemon-ports.ts`). No
 * mocks: the module is pure, and the resolver is a table.
 */

import { test, expect } from '@playwright/test';
import {
  isLocalAddress,
  namesDaemonPort,
  parseDaemonPorts,
  refusesDaemonPort,
  type HostResolver,
} from '../browser-automation/daemon-ports';

const PORTS = parseDaemonPorts('4100, 4101');

/** A resolver answering from `table`; a name not in it does not resolve. */
function resolver(table: Record<string, string[]>): HostResolver {
  return async host => {
    const addresses = table[host];
    if (addresses === undefined) throw new Error(`ERR_NAME_NOT_RESOLVED ${host}`);
    return addresses;
  };
}

test('the port list is parsed strictly', () => {
  expect([...parseDaemonPorts(' 80,443 ,x,0,70000,,8080 ')]).toEqual([80, 443, 8080]);
  expect(parseDaemonPorts(undefined).size).toBe(0);
  expect(parseDaemonPorts('').size).toBe(0);
});

test('local addresses are recognized in every spelling', () => {
  for (const address of [
    '127.0.0.1',
    '127.9.9.9',
    '0.0.0.0',
    '10.1.2.3',
    '172.16.0.1',
    '172.31.255.255',
    '192.168.1.1',
    '169.254.169.254',
    '100.64.0.1',
    '::1',
    '[::1]',
    '::',
    '::ffff:127.0.0.1',
    '::ffff:7f00:1',
    'fd00::1',
    'fe80::1',
    'not-an-address',
  ]) {
    expect(isLocalAddress(address), address).toBe(true);
  }
  for (const address of ['8.8.8.8', '172.32.0.1', '192.169.0.1', '2001:db8::1', '::ffff:8.8.8.8']) {
    expect(isLocalAddress(address), address).toBe(false);
  }
});

test('only a request naming a daemon port is considered', () => {
  expect(namesDaemonPort('http://127.0.0.1:4100/', PORTS)).toBe(true);
  expect(namesDaemonPort('ws://127.0.0.1:4101/ws', PORTS)).toBe(true);
  expect(namesDaemonPort('http://127.0.0.1:4102/', PORTS)).toBe(false);
  expect(namesDaemonPort('http://127.0.0.1/', PORTS)).toBe(false);
  expect(namesDaemonPort('http://127.0.0.1/', parseDaemonPorts('80'))).toBe(true);
  expect(namesDaemonPort('https://example.test/', parseDaemonPorts('443'))).toBe(true);
  expect(namesDaemonPort('http://127.0.0.1:4100/', new Set())).toBe(false);
  expect(namesDaemonPort('not a url', PORTS)).toBe(false);
});

test('a daemon port is refused on every local name and address', async () => {
  const resolve = resolver({
    'rebound.example': ['127.0.0.1'],
    'mixed.example': ['93.184.215.14', '::1'],
    'public.example': ['93.184.215.14'],
    'empty.example': [],
  });
  for (const url of [
    'http://127.0.0.1:4100/api/v1/sessions',
    'http://0.0.0.0:4100/',
    'http://[::1]:4100/',
    'http://[::ffff:127.0.0.1]:4100/',
    'http://localhost:4100/',
    'http://LOCALHOST.:4100/',
    'http://daemon.localhost:4100/',
    'ws://127.0.0.1:4101/ws',
    'http://192.168.1.20:4100/',
    'http://rebound.example:4100/',
    'http://mixed.example:4100/',
    'http://empty.example:4100/',
    'http://unresolvable.example:4100/',
  ]) {
    expect(await refusesDaemonPort(url, PORTS, resolve), url).toBe(true);
  }
  for (const url of [
    'http://public.example:4100/',
    'http://93.184.215.14:4100/',
    'http://127.0.0.1:4102/',
    'http://shop.localhost:4102/',
  ]) {
    expect(await refusesDaemonPort(url, PORTS, resolve), url).toBe(false);
  }
});

test('nothing is refused when no daemon port is named', async () => {
  expect(await refusesDaemonPort('http://127.0.0.1:4100/', new Set(), resolver({}))).toBe(false);
});
