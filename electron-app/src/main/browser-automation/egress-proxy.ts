/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The network of a browser the daemon hosts for an agent session
 * (specs/Browser-Automation/Browser-Command.md § "From inside a sandbox").
 *
 * The daemon starts that browser outside the session's sandbox, and the
 * session's script decides what it loads. Its network must be no wider than
 * the session's own: the session's sandbox keeps the agent from this
 * machine's loopback services, its other interfaces and the local network,
 * and a session launched without network has none at all. The daemon tells
 * the host which ({@link SESSION_NETWORK_ENV}); the host then routes every
 * request of its profile sessions through an {@link EgressProxy} in this
 * process, which decides each destination by the address it actually
 * connects to:
 *
 * - `none`: nothing is admitted.
 * - `host` (not a session's: a person's own `ah browser` at the terminal,
 *   whose profile has site modes or runs a site pack): every destination
 *   the machine reaches, as without the proxy. Such a host routes only its
 *   HTTPS through the proxy, and only for the tunnel check below.
 * - `public`: a destination is admitted only when every address its name
 *   resolves to is a public address ({@link isPublicAddress}) that is not one
 *   of this machine's own interfaces. A host the profile's `siteModes` names
 *   itself in an operator-written `sites` entry (no `source`) whose mode is
 *   `agent` or `read-only` (the operator's own statement that the profile is
 *   meant for that intranet or fixture host) may reach local addresses too;
 *   a domain entry's subdomains and an entry a site pack wrote do not: a
 *   mode is a permission to act on a site, not to reach this host's
 *   networks (`site-modes.ts` `siteModesAdmitLocalHost`). Whatever the
 *   entries say,
 *   the daemon's ports, this host's DevTools port, the proxy's own port and
 *   every open remote view are never reached on a local address
 *   ({@link EgressPolicy.forbiddenLocalPorts}).
 *
 * Tunnels a web request did not open: a `CONNECT` is admitted only when
 * {@link EgressProxyOptions.admitsTunnel} admits its target, which the host
 * answers from the tickets its request gate issues and, while a site pack's
 * script runs on the session, from the pack's declared domains
 * (`side-channels.ts` `sessionTunnelRefusal`). A page's WebRTC peer
 * connection sends its TCP (TURN over TCP, ICE-TCP) through the session's
 * proxy as a tunnel no web request asked for, so it reaches nothing; its UDP
 * is off by the WebRTC IP handling policy.
 *
 * DNS rebinding: the proxy resolves a name once, checks every address, and
 * dials the address it checked, never the name, so a name that answers the
 * check with a public address cannot be connected to a local one.
 *
 * How requests reach it: Chromium is given the proxy as its fixed proxy
 * (`session.setProxy`) for every scheme, with `<-loopback>` so loopback and
 * `localhost` names, which Chromium otherwise never proxies, go through it
 * as well. HTTPS is a `CONNECT` tunnel; plain HTTP an absolute-form request;
 * WebSockets (`ws:` and `wss:`) always a `CONNECT` tunnel through an HTTP
 * proxy. Anything else is refused (`400`).
 * https://www.electronjs.org/docs/latest/api/session#sessetproxyconfig
 * https://chromium.googlesource.com/chromium/src/+/HEAD/net/docs/proxy.md#Implicit-bypass-rules
 * https://chromium.googlesource.com/chromium/src/+/HEAD/net/docs/proxy.md#proxy-bypass-rules
 * https://www.rfc-editor.org/rfc/rfc6455#section-4.1 (a client behind a proxy
 * uses CONNECT; Chromium's WebSocket stream always tunnels through an HTTP proxy)
 *
 * The decision ({@link decideEgress}) is pure and unit-tested in
 * `__tests__/egress-proxy.test.ts`, as is the proxy, over real sockets.
 */

import {
  createServer,
  request as httpRequest,
  type IncomingMessage,
  type Server,
  type ServerResponse,
} from 'node:http';
import { connect as netConnect, isIP, type Socket } from 'node:net';
import { lookup } from 'node:dns/promises';
import { networkInterfaces } from 'node:os';
import { isLocalAddress } from './daemon-ports';

/**
 * The session's network, as the daemon tells the host it starts for an agent
 * session: `public` or `none` (`ah_cli::browser_session::DaemonBrowserHosts`).
 */
export const SESSION_NETWORK_ENV = 'AH_BROWSER_SESSION_NETWORK';
/** Set to `1` for every helper the daemon starts (`ah_cli::browser::DAEMON_HOSTED_ENV`). */
export const DAEMON_HOSTED_ENV = 'AH_BROWSER_DAEMON_HOSTED';
/** The daemon's ports (`daemon-ports.ts`); a non-empty value also marks a daemon-hosted host. */
const DAEMON_PORTS_ENV = 'AH_BROWSER_DAEMON_PORTS';

export type SessionNetwork = 'public' | 'none';

/** What a proxy admits: a session's network, or the host machine's own (`host`). */
export type EgressNetwork = SessionNetwork | 'host';

/**
 * The session network this host runs under, or `null` when the daemon does
 * not host it for an agent session (a person's own `ah browser`, which this
 * module leaves alone). Daemon-hosted and the value missing or not one of
 * the two: `none` (fail closed).
 */
export function daemonHostedSessionNetwork(
  env: Readonly<Record<string, string | undefined>>,
): SessionNetwork | null {
  const hosted = env[DAEMON_HOSTED_ENV] === '1' || (env[DAEMON_PORTS_ENV] ?? '').trim() !== '';
  if (!hosted) return null;
  const value = (env[SESSION_NETWORK_ENV] ?? '').trim();
  return value === 'public' ? 'public' : 'none';
}

// ---------------------------------------------------------------------------
// Addresses
// ---------------------------------------------------------------------------

function ipv4Octets(address: string): [number, number, number, number] | null {
  if (isIP(address) !== 4) return null;
  return address.split('.').map(Number) as [number, number, number, number];
}

/** Whether an IPv4 address is outside the public unicast space. */
function isNonPublicIpv4(address: string): boolean {
  const octets = ipv4Octets(address);
  if (octets === null) return true;
  const [a, b, c] = octets;
  return (
    isLocalAddress(address) || // this network, loopback, RFC 1918, link-local, CGNAT
    (a === 192 && b === 0 && c === 0) || // IETF protocol assignments (RFC 6890)
    (a === 192 && b === 0 && c === 2) || // TEST-NET-1
    (a === 198 && (b === 18 || b === 19)) || // benchmarking (RFC 2544)
    (a === 198 && b === 51 && c === 100) || // TEST-NET-2
    (a === 203 && b === 0 && c === 113) || // TEST-NET-3
    a >= 224 // multicast 224/4, reserved 240/4, broadcast 255.255.255.255
  );
}

/** The eight 16-bit groups of an IPv6 literal (an IPv4 tail expanded), or `null`. */
export function ipv6Groups(literal: string): number[] | null {
  let text = literal.toLowerCase();
  const zone = text.indexOf('%');
  if (zone !== -1) text = text.slice(0, zone);
  if (isIP(text) !== 6) return null;
  const tail = /(\d+\.\d+\.\d+\.\d+)$/.exec(text);
  if (tail) {
    const octets = ipv4Octets(tail[1]!);
    if (octets === null) return null;
    text =
      text.slice(0, tail.index) +
      `${((octets[0] << 8) | octets[1]).toString(16)}:${((octets[2] << 8) | octets[3]).toString(16)}`;
  }
  const [head, rest] = text.split('::') as [string, string | undefined];
  const parse = (part: string): number[] =>
    part === '' ? [] : part.split(':').map(group => parseInt(group, 16));
  const first = parse(head);
  if (rest === undefined) return first.length === 8 ? first : null;
  const last = parse(rest);
  const fill = 8 - first.length - last.length;
  if (fill < 0) return null;
  return [...first, ...new Array<number>(fill).fill(0), ...last];
}

function ipv4OfGroups(high: number, low: number): string {
  return `${high >> 8}.${high & 255}.${low >> 8}.${low & 255}`;
}

/** Whether an IPv6 address is outside the public unicast space. */
function isNonPublicIpv6(address: string): boolean {
  const g = ipv6Groups(address);
  if (g === null) return true;
  const [g0, g1, g2, g3, g4, g5, g6, g7] = g as [
    number,
    number,
    number,
    number,
    number,
    number,
    number,
    number,
  ];
  const upperZero = g0 === 0 && g1 === 0 && g2 === 0 && g3 === 0 && g4 === 0;
  if (upperZero && (g5 === 0 || g5 === 0xffff)) {
    // `::`, `::1`, IPv4-compatible (`::a.b.c.d`) and IPv4-mapped
    // (`::ffff:a.b.c.d`): the IPv4 address decides (RFC 4291 §2.5.5).
    if (g5 === 0 && g6 === 0 && (g7 === 0 || g7 === 1)) return true;
    return isNonPublicIpv4(ipv4OfGroups(g6, g7));
  }
  // IPv4-translated (`::ffff:0:a.b.c.d`, RFC 2765 §2.1): the IPv4 address
  // it carries decides too.
  if (g0 === 0 && g1 === 0 && g2 === 0 && g3 === 0 && g4 === 0xffff && g5 === 0) {
    return isNonPublicIpv4(ipv4OfGroups(g6, g7));
  }
  // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052) and the local-use
  // 64:ff9b:1::/48 (RFC 8215): the IPv4 address it carries decides.
  if (g0 === 0x64 && g1 === 0xff9b) {
    if (g2 === 1) return true;
    if (g2 === 0 && g3 === 0 && g4 === 0 && g5 === 0) return isNonPublicIpv4(ipv4OfGroups(g6, g7));
  }
  // 6to4 (2002::/16, RFC 3056) carries an IPv4 address in its next 32 bits.
  if (g0 === 0x2002) return isNonPublicIpv4(ipv4OfGroups(g1, g2));
  return (
    (g0 & 0xfe00) === 0xfc00 || // fc00::/7 unique local
    (g0 & 0xffc0) === 0xfe80 || // fe80::/10 link-local
    (g0 & 0xffc0) === 0xfec0 || // fec0::/10 deprecated site-local
    (g0 & 0xff00) === 0xff00 || // ff00::/8 multicast
    (g0 === 0x2001 && g1 === 0x0db8) || // documentation (RFC 3849)
    (g0 === 0x0100 && g1 === 0 && g2 === 0 && g3 === 0) // discard-only (RFC 6666)
  );
}

/** An address in one canonical spelling, to compare with this host's own. */
export function canonicalAddress(address: string): string {
  const bare = address.replace(/^\[|\]$/g, '');
  if (isIP(bare) === 4) return bare;
  const groups = ipv6Groups(bare);
  if (groups === null) return bare.toLowerCase();
  if (groups.slice(0, 5).every(g => g === 0) && groups[5] === 0xffff) {
    return ipv4OfGroups(groups[6]!, groups[7]!);
  }
  return groups.map(g => g.toString(16)).join(':');
}

/**
 * Whether `address` is a public unicast address that is not one of this
 * machine's own (`hostAddresses`, in {@link canonicalAddress} form).
 * Anything that is not a well-formed IP literal is not public (fail closed).
 */
export function isPublicAddress(address: string, hostAddresses: ReadonlySet<string>): boolean {
  const bare = address.replace(/^\[|\]$/g, '');
  const family = isIP(bare.replace(/%.*$/, ''));
  if (family === 0) return false;
  if (family === 4 ? isNonPublicIpv4(bare) : isNonPublicIpv6(bare)) return false;
  return !hostAddresses.has(canonicalAddress(bare));
}

/** The addresses of this machine's own interfaces, canonical ({@link canonicalAddress}). */
export function hostInterfaceAddresses(): Set<string> {
  const addresses = new Set<string>();
  for (const entries of Object.values(networkInterfaces())) {
    for (const entry of entries ?? []) {
      addresses.add(canonicalAddress(entry.address.replace(/%.*$/, '')));
    }
  }
  return addresses;
}

// ---------------------------------------------------------------------------
// The decision
// ---------------------------------------------------------------------------

/** What one Electron session's proxy admits (module docs). */
export interface EgressPolicy {
  network: EgressNetwork;
  /**
   * Whether `host` (a hostname or IP literal) may reach local addresses. The
   * host builds it from the profile's site modes (`siteModesAdmitLocalHost`):
   * only an operator-written entry naming exactly `host` admits it.
   */
  allowsLocal(host: string): boolean;
  /** Ports never reached on a local address, whatever {@link allowsLocal} says. */
  forbiddenLocalPorts(): ReadonlySet<number>;
  /** This machine's own addresses ({@link hostInterfaceAddresses}). */
  hostAddresses(): ReadonlySet<string>;
}

/**
 * `address` is dialled; `fallbacks`, when given, are dialled in order if it
 * cannot be reached (a `localhost` name, which is both `127.0.0.1` and `::1`).
 */
export type EgressDecision =
  | { admit: true; address: string; fallbacks?: string[] }
  | { admit: false; reason: string };

/**
 * Whether a connection to `host`:`port`, whose name resolved to `addresses`,
 * is admitted, and the checked address to dial (module docs).
 */
export function decideEgress(
  policy: EgressPolicy,
  host: string,
  port: number,
  addresses: readonly string[],
): EgressDecision {
  if (policy.network === 'host') {
    // The machine's own network: whatever it reaches, in the order given.
    if (addresses.length === 0) return { admit: false, reason: `${host} does not resolve` };
    return { admit: true, address: addresses[0]!, fallbacks: addresses.slice(1) };
  }
  if (policy.network !== 'public') {
    return { admit: false, reason: 'the agent session has no network' };
  }
  if (addresses.length === 0) {
    return { admit: false, reason: `${host} does not resolve` };
  }
  const own = policy.hostAddresses();
  const local = addresses.filter(address => !isPublicAddress(address, own));
  if (local.length > 0) {
    if (!policy.allowsLocal(host)) {
      return {
        admit: false,
        reason:
          `${host} is on this machine or its local network (${local.join(', ')}), which the ` +
          `agent session's sandbox does not reach`,
      };
    }
    if (policy.forbiddenLocalPorts().has(port)) {
      return {
        admit: false,
        reason: `port ${port} of ${host} is Agent Harbor's own (the daemon, DevTools or a remote view)`,
      };
    }
  }
  return { admit: true, address: addresses[0]! };
}

// ---------------------------------------------------------------------------
// The proxy
// ---------------------------------------------------------------------------

/** Resolves a name to its addresses. */
export type EgressResolver = (host: string) => Promise<string[]>;

/** The system resolver: every address, as the OS orders them. */
export const systemResolver: EgressResolver = async host =>
  (await lookup(host, { all: true, verbatim: true })).map(entry => entry.address);

/** A refused destination, for the host's run events. */
export interface EgressRefusal {
  host: string;
  port: number;
  /** `https://host:port` for a tunnel, the request URL for plain HTTP. */
  url: string;
  reason: string;
}

export interface EgressProxyOptions {
  policy: EgressPolicy;
  /**
   * Why a `CONNECT` tunnel to `host`:`port` is refused although the network
   * admits it, or `null`: the host refuses a tunnel none of the session's
   * web requests opened, and one outside a running site pack's domains
   * (`side-channels.ts` `sessionTunnelRefusal`). Absent: every tunnel the
   * network admits.
   */
  admitsTunnel?: (host: string, port: number) => string | null;
  resolve?: EgressResolver;
  onRefused?: (refusal: EgressRefusal) => void;
  /** Bound on a request head and on dialling the destination. */
  timeoutMs?: number;
  /**
   * Opens the connection to a checked address (`net.connect`); tests pass
   * one that records the address it is given.
   */
  connect?: (target: { host: string; port: number }) => Socket;
}

/** The largest request head the proxy reads. */
const MAX_HEAD_BYTES = 16 * 1024;
const DEFAULT_TIMEOUT_MS = 30_000;
/** Hop-by-hop headers (RFC 9110 §7.6.1) and the proxy's own, never forwarded. */
const HOP_BY_HOP = new Set([
  'connection',
  'keep-alive',
  'proxy-connection',
  'proxy-authorization',
  'proxy-authenticate',
  'te',
  'trailer',
  'transfer-encoding',
  'upgrade',
]);

/** `host:port` of a CONNECT target (`[v6]:port` too), or `null`. */
export function parseAuthority(authority: string): { host: string; port: number } | null {
  const match = /^(?:\[([0-9A-Fa-f:.%]+)\]|([^:[\]/@\s]+)):(\d{1,5})$/.exec(authority);
  if (match === null) return null;
  const port = Number(match[3]);
  if (port < 1 || port > 65535) return null;
  return { host: (match[1] ?? match[2]!).toLowerCase(), port };
}

/** The names RFC 6761 §6.3 reserves for loopback resolve there, without a lookup. */
function isLocalhostName(host: string): boolean {
  const name = host.replace(/\.$/, '');
  return name === 'localhost' || name.endsWith('.localhost');
}

/**
 * The filtering proxy of one Electron session (module docs). `start()`
 * answers its port; `stop()` closes it and every connection it carries.
 */
export class EgressProxy {
  private server: Server | null = null;
  private readonly sockets = new Set<Socket>();
  private boundPort = 0;
  private readonly resolve: EgressResolver;
  private readonly timeoutMs: number;
  private readonly connectTo: (target: { host: string; port: number }) => Socket;

  constructor(private readonly options: EgressProxyOptions) {
    this.resolve = options.resolve ?? systemResolver;
    this.timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
    this.connectTo = options.connect ?? (target => netConnect(target));
  }

  get port(): number {
    return this.boundPort;
  }

  async start(): Promise<number> {
    const server = createServer({ maxHeaderSize: MAX_HEAD_BYTES }, (req, res) => {
      void this.forward(req, res);
    });
    server.headersTimeout = this.timeoutMs;
    server.requestTimeout = 0;
    server.on('connection', socket => {
      this.sockets.add(socket);
      socket.on('close', () => this.sockets.delete(socket));
    });
    server.on('connect', (req: IncomingMessage, socket: Socket, head: Buffer) => {
      void this.tunnel(req, socket, head);
    });
    // A WebSocket reaches a proxy as a CONNECT tunnel; an upgrade addressed
    // to the proxy itself is not a request it serves.
    server.on('upgrade', (_req: IncomingMessage, socket: Socket) => {
      socket.end('HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n');
    });
    server.on('clientError', (_error, socket) => {
      if (socket.writable) socket.end('HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n');
      else socket.destroy();
    });
    await new Promise<void>((resolve, reject) => {
      server.once('error', reject);
      server.listen(0, '127.0.0.1', () => resolve());
    });
    const address = server.address();
    if (address === null || typeof address === 'string') {
      server.close();
      throw new Error('the egress proxy has no TCP address');
    }
    this.server = server;
    this.boundPort = address.port;
    return this.boundPort;
  }

  stop(): void {
    this.server?.close();
    this.server = null;
    for (const socket of this.sockets) socket.destroy();
    this.sockets.clear();
  }

  /**
   * The refusal the proxy would give a request for `url` (a web URL), or
   * `null`. A URL of another scheme is refused: the proxy carries only
   * these. Recorded through `onRefused` like a refused request.
   */
  async check(url: string): Promise<EgressRefusal | null> {
    let parsed: URL;
    try {
      parsed = new URL(url);
    } catch {
      return { host: '', port: 0, url, reason: 'not a URL' };
    }
    const defaults: Record<string, number> = { 'http:': 80, 'ws:': 80, 'https:': 443, 'wss:': 443 };
    const defaultPort = defaults[parsed.protocol];
    if (defaultPort === undefined) {
      return { host: '', port: 0, url, reason: `${parsed.protocol} is not a web URL` };
    }
    const host = parsed.hostname.replace(/^\[|\]$/g, '').toLowerCase();
    const port = parsed.port === '' ? defaultPort : Number(parsed.port);
    const decision = await this.decide(host, port, url);
    return decision.admit ? null : { host, port, url, reason: decision.reason };
  }

  /** Resolve once and decide; the address to dial, or the refusal. */
  private async decide(host: string, port: number, url: string): Promise<EgressDecision> {
    let decision: EgressDecision;
    if (port === this.boundPort) {
      decision = { admit: false, reason: 'the egress proxy itself' };
    } else {
      let addresses: string[];
      const bare = host.replace(/^\[|\]$/g, '');
      try {
        addresses =
          isIP(bare) !== 0
            ? [bare]
            : isLocalhostName(host)
              ? ['127.0.0.1', '::1']
              : this.options.policy.network === 'host'
                ? // Dialled by name: nothing is checked against the address,
                  // and Node tries each address family the name has.
                  // https://nodejs.org/api/net.html#socketconnectoptions-connectlistener
                  [bare]
                : await this.resolve(host);
      } catch {
        addresses = [];
      }
      decision = decideEgress(this.options.policy, host, port, addresses);
    }
    if (!decision.admit) {
      this.options.onRefused?.({ host, port, url, reason: decision.reason });
    }
    return decision;
  }

  /** Dial the decision's address, then each fallback in turn, until one connects. */
  private async dialDecided(
    decision: { address: string; fallbacks?: string[] },
    port: number,
  ): Promise<Socket> {
    const candidates = [decision.address, ...(decision.fallbacks ?? [])];
    let lastError: unknown;
    for (const address of candidates) {
      try {
        return await this.dial(address, port);
      } catch (error) {
        lastError = error;
      }
    }
    throw lastError instanceof Error ? lastError : new Error('connect failed');
  }

  /** Dial `address`:`port`, bounded by the timeout. */
  private dial(address: string, port: number): Promise<Socket> {
    return new Promise((resolve, reject) => {
      const upstream = this.connectTo({ host: address, port });
      const timer = setTimeout(() => {
        upstream.destroy();
        reject(new Error('connect timed out'));
      }, this.timeoutMs);
      upstream.once('connect', () => {
        clearTimeout(timer);
        resolve(upstream);
      });
      upstream.once('error', error => {
        clearTimeout(timer);
        reject(error);
      });
    });
  }

  private async tunnel(req: IncomingMessage, client: Socket, head: Buffer): Promise<void> {
    client.on('error', () => client.destroy());
    const target = parseAuthority(req.url ?? '');
    if (target === null) {
      client.end('HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n');
      return;
    }
    const authority = target.host.includes(':') ? `[${target.host}]` : target.host;
    const url = `https://${authority}:${target.port}`;
    // A tunnel no web request opened (a WebRTC peer connection's TCP) is
    // refused before the name is even resolved.
    const tunnelRefusal = this.options.admitsTunnel?.(target.host, target.port) ?? null;
    if (tunnelRefusal !== null) {
      this.options.onRefused?.({
        host: target.host,
        port: target.port,
        url,
        reason: tunnelRefusal,
      });
      client.end('HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
      return;
    }
    const decision = await this.decide(target.host, target.port, url);
    if (!decision.admit) {
      client.end('HTTP/1.1 403 Forbidden\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
      return;
    }
    let upstream: Socket;
    try {
      upstream = await this.dialDecided(decision, target.port);
    } catch {
      client.end('HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\nContent-Length: 0\r\n\r\n');
      return;
    }
    this.sockets.add(upstream);
    upstream.on('close', () => {
      this.sockets.delete(upstream);
      client.destroy();
    });
    upstream.on('error', () => upstream.destroy());
    client.on('close', () => upstream.destroy());
    client.write('HTTP/1.1 200 Connection Established\r\n\r\n');
    if (head.length > 0) upstream.write(head);
    client.pipe(upstream);
    upstream.pipe(client);
  }

  private async forward(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const refuse = (status: number): void => {
      res.writeHead(status, { 'content-length': '0', connection: 'close' });
      res.end();
    };
    let url: URL;
    try {
      url = new URL(req.url ?? '');
    } catch {
      refuse(400);
      return;
    }
    if (url.protocol !== 'http:' || url.username !== '' || url.password !== '') {
      refuse(400);
      return;
    }
    const host = url.hostname.replace(/^\[|\]$/g, '').toLowerCase();
    const port = url.port === '' ? 80 : Number(url.port);
    const decision = await this.decide(host, port, url.toString());
    if (!decision.admit) {
      refuse(403);
      return;
    }
    const headers: Record<string, string | string[]> = {};
    const listed = new Set(
      String(req.headers.connection ?? '')
        .split(',')
        .map(name => name.trim().toLowerCase()),
    );
    for (const [name, value] of Object.entries(req.headers)) {
      if (value === undefined || HOP_BY_HOP.has(name) || listed.has(name)) continue;
      headers[name] = value;
    }
    headers.host = url.host;
    const upstream = httpRequest({
      host: decision.address,
      port,
      method: req.method,
      path: `${url.pathname}${url.search}`,
      headers,
      setHost: false,
      // No agent: every request gets its own connection, opened by
      // `createConnection` to the checked address (Node uses it only when
      // `agent` is not given; https://nodejs.org/api/http.html#httprequestoptions-callback).
      createConnection: () => this.connectTo({ host: decision.address, port }),
      timeout: this.timeoutMs,
    });
    upstream.on('timeout', () => upstream.destroy(new Error('timed out')));
    upstream.on('response', answer => {
      const answerHeaders: Record<string, string | string[]> = {};
      for (const [name, value] of Object.entries(answer.headers)) {
        if (value === undefined || HOP_BY_HOP.has(name)) continue;
        answerHeaders[name] = value;
      }
      res.writeHead(answer.statusCode ?? 502, answerHeaders);
      answer.pipe(res);
    });
    upstream.on('error', () => {
      if (!res.headersSent) refuse(502);
      else res.destroy();
    });
    req.pipe(upstream);
  }
}
