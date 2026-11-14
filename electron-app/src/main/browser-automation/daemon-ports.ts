/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The daemon's own ports, refused to a browser the daemon hosts for an agent
 * session (specs/Browser-Automation/Browser-Command.md § "From inside a
 * sandbox").
 *
 * The daemon starts that browser outside the session's sandbox, so its pages
 * reach whatever this machine reaches, and the session's script decides what
 * they load. The daemon's main REST port takes the unauthenticated
 * single-user path on loopback (specs/Sensitive-Data-Sources.md § "Daemon
 * authentication as implemented"): the session's sandbox never lets the agent
 * reach it, and a page the agent's script loads there (`browser.goto`, then
 * `browser.fetch` or page script, all same-origin) would drive the whole
 * daemon, starting unsandboxed tasks included. So the daemon names its ports
 * to the browser host it starts ({@link DAEMON_PORTS_ENV}), and the host
 * refuses every request to one of them on a local address: a loopback,
 * unspecified, private or link-local IP literal, `localhost` and its
 * subdomains (which Chromium resolves to loopback itself), and any other name
 * that resolves to such an address or does not resolve. The name is resolved
 * with the session's own resolver (Electron's `session.resolveHost`), whose
 * host cache the request then uses, so a name cannot answer the check with a
 * public address and the connection with a loopback one within the cache's
 * lifetime.
 *
 * Pure: no Electron import (the resolver is passed in), unit-tested in
 * `__tests__/daemon-ports.test.ts`.
 */

import { isIP } from 'node:net';

/**
 * The environment variable the daemon's browser host reads: the daemon's
 * listener ports, comma separated (`ah_cli::browser_session::DaemonBrowserHosts`).
 */
export const DAEMON_PORTS_ENV = 'AH_BROWSER_DAEMON_PORTS';

/** Resolves a host name to its addresses (`session.resolveHost`). */
export type HostResolver = (host: string) => Promise<string[]>;

/** The ports listed in `raw` ({@link DAEMON_PORTS_ENV}); malformed entries are skipped. */
export function parseDaemonPorts(raw: string | undefined): ReadonlySet<number> {
  const ports = new Set<number>();
  for (const part of (raw ?? '').split(',')) {
    const trimmed = part.trim();
    if (!/^\d{1,5}$/.test(trimmed)) continue;
    const port = Number(trimmed);
    if (port > 0 && port <= 65535) ports.add(port);
  }
  return ports;
}

/** The port `url` connects to (its explicit port, else its scheme's default). */
function effectivePort(url: URL): number | null {
  if (url.port !== '') return Number(url.port);
  switch (url.protocol) {
    case 'http:':
    case 'ws:':
      return 80;
    case 'https:':
    case 'wss:':
      return 443;
    default:
      return null;
  }
}

function ipv4Octets(address: string): number[] | null {
  const parts = address.split('.');
  if (parts.length !== 4) return null;
  const octets = parts.map(Number);
  return octets.every(octet => Number.isInteger(octet) && octet >= 0 && octet <= 255)
    ? octets
    : null;
}

function isLocalIpv4(address: string): boolean {
  const octets = ipv4Octets(address);
  if (octets === null) return true;
  const [a, b] = octets as [number, number, number, number];
  return (
    a === 0 || // "this network", 0.0.0.0 connects to this host
    a === 127 || // loopback
    a === 10 || // RFC 1918
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    (a === 169 && b === 254) || // link-local
    (a === 100 && b >= 64 && b <= 127) // RFC 6598 shared address space
  );
}

/**
 * Whether `address` (an IP literal, without brackets) is an address of this
 * machine or its local network. Anything that is not a well-formed literal
 * counts as local (fail closed).
 */
export function isLocalAddress(address: string): boolean {
  const literal = address.replace(/^\[|\]$/g, '').toLowerCase();
  const family = isIP(literal);
  if (family === 4) return isLocalIpv4(literal);
  if (family !== 6) return true;
  // IPv4-mapped (`::ffff:127.0.0.1`) and the deprecated IPv4-compatible
  // form are the IPv4 address they carry.
  const mapped = /^::(?:ffff:)?(\d+\.\d+\.\d+\.\d+)$/.exec(literal);
  if (mapped) return isLocalIpv4(mapped[1]!);
  const hexMapped = /^::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})$/.exec(literal);
  if (hexMapped) {
    const high = parseInt(hexMapped[1]!, 16);
    const low = parseInt(hexMapped[2]!, 16);
    return isLocalIpv4(`${high >> 8}.${high & 255}.${low >> 8}.${low & 255}`);
  }
  if (literal === '::' || literal === '::1') return true;
  const first = parseInt(literal.split(':')[0] || '0', 16);
  return (
    (first & 0xfe00) === 0xfc00 || // fc00::/7 unique local
    (first & 0xffc0) === 0xfe80 // fe80::/10 link-local
  );
}

/**
 * Whether `url` names one of the daemon's `ports` at all (no resolution):
 * only such a request needs {@link refusesDaemonPort}.
 */
export function namesDaemonPort(url: string, ports: ReadonlySet<number>): boolean {
  if (ports.size === 0) return false;
  try {
    const port = effectivePort(new URL(url));
    return port !== null && ports.has(port);
  } catch {
    return false;
  }
}

/**
 * Whether a request to `url` must be refused because it would reach one of
 * the daemon's `ports` on this machine or its local network (module docs).
 */
export async function refusesDaemonPort(
  url: string,
  ports: ReadonlySet<number>,
  resolve: HostResolver,
): Promise<boolean> {
  if (!namesDaemonPort(url, ports)) return false;
  let host: string;
  try {
    host = new URL(url).hostname.toLowerCase().replace(/\.$/, '');
  } catch {
    return true;
  }
  const bare = host.replace(/^\[|\]$/g, '');
  if (isIP(bare) !== 0) return isLocalAddress(bare);
  if (host === '' || host === 'localhost' || host.endsWith('.localhost')) return true;
  try {
    const addresses = await resolve(host);
    return addresses.length === 0 || addresses.some(isLocalAddress);
  } catch {
    return true;
  }
}
