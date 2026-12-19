/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the network of a browser the daemon hosts for an agent session
 * (`browser-automation/egress-proxy.ts`): the pure decision, and the proxy
 * itself over real loopback sockets (a fixture server, CONNECT tunnels and
 * absolute-form requests, the resolver a table).
 */

import { test, expect } from '@playwright/test';
import { createServer, request as httpRequest, type Server } from 'node:http';
import { connect, type AddressInfo } from 'node:net';
import {
  EgressProxy,
  canonicalAddress,
  daemonHostedSessionNetwork,
  decideEgress,
  ipv6Groups,
  isPublicAddress,
  parseAuthority,
  type EgressPolicy,
  type EgressRefusal,
  type EgressResolver,
} from '../browser-automation/egress-proxy';
import {
  parseSiteModesConfig,
  siteModeForUrl,
  siteModesAdmitLocalHost,
  sitePackPolicy,
  type SitePolicy,
} from '../browser-automation/site-modes';
import { TunnelTickets, sessionTunnelRefusal } from '../browser-automation/side-channels';

const NONE = new Set<string>();

function policy(overrides: Partial<EgressPolicy> = {}): EgressPolicy {
  return {
    network: 'public',
    allowsLocal: () => false,
    forbiddenLocalPorts: () => new Set<number>(),
    hostAddresses: () => NONE,
    ...overrides,
  };
}

test.describe('which network a host runs under', () => {
  test('only a daemon-hosted host has one, and it fails closed', () => {
    expect(daemonHostedSessionNetwork({})).toBeNull();
    expect(daemonHostedSessionNetwork({ AH_BROWSER_SESSION_NETWORK: 'public' })).toBeNull();
    expect(daemonHostedSessionNetwork({ AH_BROWSER_DAEMON_HOSTED: '1' })).toBe('none');
    expect(
      daemonHostedSessionNetwork({
        AH_BROWSER_DAEMON_HOSTED: '1',
        AH_BROWSER_SESSION_NETWORK: 'public',
      }),
    ).toBe('public');
    expect(
      daemonHostedSessionNetwork({
        AH_BROWSER_DAEMON_PORTS: '4100',
        AH_BROWSER_SESSION_NETWORK: 'PUBLIC',
      }),
    ).toBe('none');
    expect(
      daemonHostedSessionNetwork({
        AH_BROWSER_DAEMON_PORTS: '4100',
        AH_BROWSER_SESSION_NETWORK: '',
      }),
    ).toBe('none');
    expect(daemonHostedSessionNetwork({ AH_BROWSER_DAEMON_PORTS: ' ' })).toBeNull();
  });
});

test.describe('public addresses', () => {
  test('every non-public range is refused, in every spelling', () => {
    for (const address of [
      '0.0.0.0',
      '0.1.2.3',
      '127.0.0.1',
      '127.255.0.1',
      '10.1.2.3',
      '172.16.0.1',
      '172.31.255.255',
      '192.168.1.1',
      '169.254.169.254',
      '100.64.0.1',
      '100.127.255.255',
      '192.0.0.8',
      '192.0.2.1',
      '198.18.0.1',
      '198.51.100.7',
      '203.0.113.9',
      '224.0.0.1',
      '239.255.255.250',
      '240.0.0.1',
      '255.255.255.255',
      '::',
      '::1',
      '[::1]',
      'fc00::1',
      'fd12:3456::1',
      'fe80::1',
      'fe80::1%lo0',
      'febf::1',
      'fec0::1',
      'ff02::1',
      'ff05::2',
      '::ffff:127.0.0.1',
      '::ffff:7f00:1',
      '::ffff:10.0.0.1',
      '::127.0.0.1',
      '::a00:1',
      '::ffff:0:127.0.0.1',
      '::ffff:0:a00:1',
      '64:ff9b::7f00:1',
      '64:ff9b::192.168.0.1',
      '64:ff9b:1::1',
      '2002:7f00:1::1',
      '2002:c0a8:101::1',
      '2001:db8::1',
      '100::1',
      'not-an-address',
      '',
      '1.2.3',
    ]) {
      expect(isPublicAddress(address, NONE), address).toBe(false);
    }
    for (const address of [
      '93.184.215.14',
      '8.8.8.8',
      '172.32.0.1',
      '100.128.0.1',
      '2606:4700::6810:85e5',
      '::ffff:8.8.8.8',
      '64:ff9b::808:808',
      '2002:808:808::1',
      '::ffff:0:808:808',
    ]) {
      expect(isPublicAddress(address, NONE), address).toBe(true);
    }
  });

  test("this machine's own interface addresses are not public", () => {
    const own = new Set([canonicalAddress('203.0.114.5'), canonicalAddress('2606:4700:0:0::1')]);
    expect(isPublicAddress('203.0.114.5', own)).toBe(false);
    expect(isPublicAddress('::ffff:203.0.114.5', own)).toBe(false);
    expect(isPublicAddress('2606:4700::1', own)).toBe(false);
    expect(isPublicAddress('203.0.114.6', own)).toBe(true);
  });

  test('IPv6 literals are expanded exactly', () => {
    expect(ipv6Groups('::1')).toEqual([0, 0, 0, 0, 0, 0, 0, 1]);
    expect(ipv6Groups('::ffff:1.2.3.4')).toEqual([0, 0, 0, 0, 0, 0xffff, 0x102, 0x304]);
    expect(ipv6Groups('2001:db8::')).toEqual([0x2001, 0xdb8, 0, 0, 0, 0, 0, 0]);
    expect(ipv6Groups('1.2.3.4')).toBeNull();
  });
});

test.describe('the decision', () => {
  test('a session without network reaches nothing', () => {
    expect(
      decideEgress(policy({ network: 'none' }), 'example.com', 443, ['93.184.215.14']),
    ).toEqual({ admit: false, reason: 'the agent session has no network' });
  });

  test('a public destination is admitted at the address that was checked', () => {
    expect(
      decideEgress(policy(), 'example.com', 443, ['93.184.215.14', '2606:4700::6810:85e5']),
    ).toEqual({ admit: true, address: '93.184.215.14' });
  });

  test('a name with any local address, or none, is refused', () => {
    for (const addresses of [['93.184.215.14', '127.0.0.1'], ['10.0.0.1'], []]) {
      const decision = decideEgress(policy(), 'shop.example', 80, addresses);
      expect(decision.admit, addresses.join(',')).toBe(false);
    }
  });

  test('an explicit site entry reaches local addresses, never a forbidden port', () => {
    const allowed = policy({
      allowsLocal: host => host === 'shop.localhost',
      forbiddenLocalPorts: () => new Set([4100, 9222]),
    });
    expect(decideEgress(allowed, 'shop.localhost', 8080, ['127.0.0.1'])).toEqual({
      admit: true,
      address: '127.0.0.1',
    });
    expect(decideEgress(allowed, 'other.localhost', 8080, ['127.0.0.1']).admit).toBe(false);
    for (const port of [4100, 9222]) {
      const decision = decideEgress(allowed, 'shop.localhost', port, ['127.0.0.1']);
      expect(decision.admit, String(port)).toBe(false);
    }
    // A forbidden port of a public host is that host's, not this machine's.
    expect(decideEgress(allowed, 'example.com', 4100, ['93.184.215.14']).admit).toBe(true);
  });

  test('the site-mode allowance names only explicit entries that let an agent in', () => {
    const modes = parseSiteModesConfig({
      default: 'agent',
      sites: [
        { site: 'shop.localhost', mode: 'agent' },
        { site: 'intranet.example', mode: 'read-only' },
        { site: 'admin.intranet.example', mode: 'operator-only' },
        { site: '10.0.0.5', mode: 'agent' },
      ],
    });
    // What the automation host gives its proxy (`AutomationRpc.egressPolicy`).
    const allows = (host: string): boolean => siteModesAdmitLocalHost(modes, host);
    expect(allows('shop.localhost')).toBe(true);
    expect(allows('intranet.example')).toBe(true);
    // A domain entry gives its subdomains its mode, not the exception
    // (Browser-Command.md § "From inside a sandbox").
    expect(allows('a.shop.localhost')).toBe(false);
    expect(allows('wiki.intranet.example')).toBe(false);
    expect(allows('admin.intranet.example')).toBe(false);
    expect(allows('10.0.0.5')).toBe(true);
    expect(allows('10.0.0.6')).toBe(false);
    // The default is not an entry.
    expect(allows('localhost')).toBe(false);
    expect(allows('::1')).toBe(false);
  });

  test('CONNECT authorities are parsed strictly', () => {
    expect(parseAuthority('example.com:443')).toEqual({ host: 'example.com', port: 443 });
    expect(parseAuthority('[::1]:8080')).toEqual({ host: '::1', port: 8080 });
    for (const bad of ['example.com', 'a@b:1', 'x:0', 'x:70000', ':443', 'a b:1', '/x:1']) {
      expect(parseAuthority(bad), bad).toBeNull();
    }
  });
});

// A site mode is not network authority (Browser-Command.md § "From inside a
// sandbox"): an operator entry `corp.example` and an entry a site pack wrote,
// `supplier.example`, both of mode `agent`. Only `corp.example` itself may
// reach a local address; `a.corp.example` and `supplier.example` keep their
// mode on the public network but never reach this host's networks.
const OPERATOR_AND_PACK_MODES: SitePolicy = parseSiteModesConfig({
  default: 'read-only',
  sites: [
    { site: 'corp.example', mode: 'agent' },
    { site: 'supplier.example', mode: 'agent', source: 'site-pack:example-extension/supplier' },
  ],
});

/** The proxy policy the automation host builds from those modes. */
function operatorAndPackPolicy(overrides: Partial<EgressPolicy> = {}): EgressPolicy {
  return policy({
    allowsLocal: host => siteModesAdmitLocalHost(OPERATOR_AND_PACK_MODES, host),
    ...overrides,
  });
}

test.describe('a site mode is not network authority', () => {
  test("a domain entry's subdomain and a pack-written entry never reach a local address", () => {
    const egress = operatorAndPackPolicy();
    for (const address of ['10.1.2.3', '192.168.1.20', '127.0.0.1', '169.254.1.1', 'fd00::5']) {
      for (const host of ['a.corp.example', 'supplier.example', 'a.supplier.example']) {
        const decision = decideEgress(egress, host, 443, [address]);
        expect(decision.admit, `${host} at ${address}`).toBe(false);
        expect(decision.admit ? '' : decision.reason, `${host} at ${address}`).toContain(
          'which the agent session',
        );
      }
      // The operator's entry for the host itself reaches it.
      expect(decideEgress(egress, 'corp.example', 443, [address]), address).toEqual({
        admit: true,
        address,
      });
    }
    // An address of this machine's own interfaces is local too.
    const own = operatorAndPackPolicy({ hostAddresses: () => new Set(['203.0.113.7']) });
    expect(decideEgress(own, 'a.corp.example', 443, ['203.0.113.7']).admit).toBe(false);
    expect(decideEgress(own, 'supplier.example', 443, ['203.0.113.7']).admit).toBe(false);
    expect(decideEgress(own, 'corp.example', 443, ['203.0.113.7']).admit).toBe(true);
  });

  test('their modes are unchanged, and they still reach public addresses', () => {
    const egress = operatorAndPackPolicy();
    for (const host of ['a.corp.example', 'supplier.example', 'corp.example']) {
      expect(decideEgress(egress, host, 443, ['93.184.215.14']), host).toEqual({
        admit: true,
        address: '93.184.215.14',
      });
      expect(siteModeForUrl(OPERATOR_AND_PACK_MODES, `https://${host}/`)?.mode, host).toBe('agent');
    }
    expect(siteModeForUrl(OPERATOR_AND_PACK_MODES, 'https://a.corp.example/')?.site).toBe(
      'corp.example',
    );
  });

  test('the proxy refuses them on loopback and reaches the operator-named host', async () => {
    const site = await fixtureSite();
    try {
      // Every name answers its first (and only) lookup with loopback.
      const resolver: EgressResolver = async () => ['127.0.0.1'];
      await withProxy(operatorAndPackPolicy(), resolver, async (port, refusals) => {
        for (const host of ['a.corp.example', 'supplier.example']) {
          expect((await proxiedGet(port, `http://${host}:${site.port}/`)).status, host).toBe(403);
          const tunnel = await connectThrough(port, `${host}:${site.port}`);
          expect(tunnel.status, host).toContain(' 403 ');
        }
        expect(refusals.map(r => r.host)).toEqual([
          'a.corp.example',
          'a.corp.example',
          'supplier.example',
          'supplier.example',
        ]);
        const plain = await proxiedGet(port, `http://corp.example:${site.port}/`);
        expect(plain.status).toBe(200);
        expect(plain.body).toContain(`site saw host=corp.example:${site.port}`);
        expect((await connectThrough(port, `corp.example:${site.port}`)).status).toContain(' 200 ');
        expect(refusals).toHaveLength(4);
      });
    } finally {
      site.server.close();
    }
  });

  test('a rebinding subdomain stays refused once its name answers loopback', async () => {
    const site = await fixtureSite();
    try {
      // `a.corp.example` answers its first lookup with a public address and
      // every later one with loopback; the stand-in connector records what
      // it is asked to dial and reaches the fixture site in its place.
      let lookups = 0;
      const rebinding: EgressResolver = async () => {
        lookups += 1;
        return lookups === 1 ? ['93.184.215.14'] : ['127.0.0.1'];
      };
      const dialled: string[] = [];
      const refusals: EgressRefusal[] = [];
      const proxy = new EgressProxy({
        policy: operatorAndPackPolicy(),
        resolve: rebinding,
        onRefused: r => refusals.push(r),
        connect: target => {
          dialled.push(`${target.host}:${target.port}`);
          return connect(site.port, '127.0.0.1');
        },
      });
      const port = await proxy.start();
      try {
        const first = await proxiedGet(port, `http://a.corp.example:${site.port}/`);
        expect(first.status).toBe(200);
        expect(dialled).toEqual([`93.184.215.14:${site.port}`]);
        const rebound = await connectThrough(port, `a.corp.example:${site.port}`);
        expect(rebound.status).toContain(' 403 ');
        expect((await proxiedGet(port, `http://a.corp.example:${site.port}/`)).status).toBe(403);
        expect(lookups).toBe(3);
        expect(dialled).toEqual([`93.184.215.14:${site.port}`]);
        expect(refusals.map(r => r.host)).toEqual(['a.corp.example', 'a.corp.example']);
      } finally {
        proxy.stop();
      }
    } finally {
      site.server.close();
    }
  });
});

// ---------------------------------------------------------------------------
// The proxy, over real sockets
// ---------------------------------------------------------------------------

/** A fixture site on 127.0.0.1 that answers with the Host it was asked for. */
async function fixtureSite(): Promise<{ server: Server; port: number }> {
  const server = createServer((req, res) => {
    res.writeHead(200, { 'content-type': 'text/plain' });
    res.end(`site saw host=${req.headers.host} proxy=${req.headers['proxy-authorization'] ?? ''}`);
  });
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', () => resolve()));
  return { server, port: (server.address() as AddressInfo).port };
}

/** An absolute-form GET through the proxy: the status and body. */
function proxiedGet(proxyPort: number, url: string): Promise<{ status: number; body: string }> {
  return new Promise((resolve, reject) => {
    const req = httpRequest({
      host: '127.0.0.1',
      port: proxyPort,
      method: 'GET',
      path: url,
      headers: {
        host: URL.canParse(url) ? new URL(url).host : 'example.com',
        'proxy-authorization': 'Basic c2VjcmV0',
      },
      agent: false,
    });
    req.on('response', res => {
      let body = '';
      res.setEncoding('utf8');
      res.on('data', chunk => (body += chunk));
      res.on('end', () => resolve({ status: res.statusCode ?? 0, body }));
    });
    req.on('error', reject);
    req.end();
  });
}

/** A CONNECT through the proxy, then a GET in the tunnel: the status line and the tunnel's answer. */
function connectThrough(
  proxyPort: number,
  authority: string,
): Promise<{ status: string; tunnelled: string }> {
  return new Promise((resolve, reject) => {
    const socket = connect(proxyPort, '127.0.0.1');
    let received = '';
    let status = '';
    socket.setEncoding('utf8');
    socket.on('connect', () => {
      socket.write(`CONNECT ${authority} HTTP/1.1\r\nHost: ${authority}\r\n\r\n`);
    });
    socket.on('data', (chunk: string) => {
      received += chunk;
      if (status === '' && received.includes('\r\n\r\n')) {
        status = received.split('\r\n')[0]!;
        received = received.slice(received.indexOf('\r\n\r\n') + 4);
        if (status.includes(' 200 ')) {
          socket.write(`GET / HTTP/1.1\r\nHost: ${authority}\r\nConnection: close\r\n\r\n`);
        }
      }
    });
    socket.on('end', () => resolve({ status, tunnelled: received }));
    socket.on('error', reject);
  });
}

async function withProxy(
  egress: EgressPolicy,
  resolve: EgressResolver,
  body: (port: number, refusals: EgressRefusal[]) => Promise<void>,
  admitsTunnel?: (host: string, port: number) => string | null,
): Promise<void> {
  const refusals: EgressRefusal[] = [];
  const proxy = new EgressProxy({
    policy: egress,
    resolve,
    onRefused: r => refusals.push(r),
    ...(admitsTunnel !== undefined ? { admitsTunnel } : {}),
  });
  const port = await proxy.start();
  try {
    await body(port, refusals);
  } finally {
    proxy.stop();
  }
}

const noResolver: EgressResolver = async host => {
  throw new Error(`ENOTFOUND ${host}`);
};

test.describe('the proxy', () => {
  test('a loopback site is refused under a public network, by name and by literal', async () => {
    const site = await fixtureSite();
    try {
      await withProxy(policy(), noResolver, async (port, refusals) => {
        for (const host of ['127.0.0.1', 'localhost', 'shop.localhost']) {
          const plain = await proxiedGet(port, `http://${host}:${site.port}/`);
          expect(plain.status, host).toBe(403);
          const tunnel = await connectThrough(port, `${host}:${site.port}`);
          expect(tunnel.status, host).toContain(' 403 ');
        }
        const ipv6 = await connectThrough(port, `[::1]:${site.port}`);
        expect(ipv6.status).toContain(' 403 ');
        expect(refusals.map(r => r.host)).toContain('shop.localhost');
        expect(refusals[0]!.url).toBe(`http://127.0.0.1:${site.port}/`);
        expect(refusals.at(-1)!.url).toBe(`https://[::1]:${site.port}`);
      });
    } finally {
      site.server.close();
    }
  });

  test('a site entry admits the fixture site, plain and tunnelled, with its Host kept', async () => {
    const site = await fixtureSite();
    try {
      await withProxy(
        policy({ allowsLocal: host => host === 'shop.localhost' }),
        noResolver,
        async port => {
          const plain = await proxiedGet(port, `http://shop.localhost:${site.port}/item`);
          expect(plain.status).toBe(200);
          // The Host is the site's name; the proxy's own credentials never
          // reach the site.
          expect(plain.body).toBe(`site saw host=shop.localhost:${site.port} proxy=`);
          const tunnel = await connectThrough(port, `shop.localhost:${site.port}`);
          expect(tunnel.status).toContain(' 200 ');
          expect(tunnel.tunnelled).toContain(`site saw host=shop.localhost:${site.port}`);
        },
      );
    } finally {
      site.server.close();
    }
  });

  test("the daemon's port, and the proxy's own, are refused even with the allowance", async () => {
    const site = await fixtureSite();
    try {
      await withProxy(
        policy({
          allowsLocal: () => true,
          forbiddenLocalPorts: () => new Set([site.port]),
        }),
        noResolver,
        async port => {
          expect((await proxiedGet(port, `http://shop.localhost:${site.port}/`)).status).toBe(403);
          expect((await connectThrough(port, `127.0.0.1:${site.port}`)).status).toContain(' 403 ');
          expect((await connectThrough(port, `127.0.0.1:${port}`)).status).toContain(' 403 ');
        },
      );
    } finally {
      site.server.close();
    }
  });

  test('a name is resolved once and the checked address is dialled (DNS rebinding)', async () => {
    const site = await fixtureSite();
    try {
      // The name answers the check with a public address and would answer a
      // second lookup with loopback. The proxy must look it up once and dial
      // the public answer; the stand-in connector records the address it is
      // given and reaches the fixture site in its place.
      let lookups = 0;
      const rebinding: EgressResolver = async () => {
        lookups += 1;
        return lookups === 1 ? ['93.184.215.14'] : ['127.0.0.1'];
      };
      const dialled: string[] = [];
      const proxy = new EgressProxy({
        policy: policy(),
        resolve: rebinding,
        connect: target => {
          dialled.push(`${target.host}:${target.port}`);
          return connect(site.port, '127.0.0.1');
        },
      });
      const port = await proxy.start();
      try {
        const plain = await proxiedGet(port, `http://rebind.example:${site.port}/`);
        expect(plain.status).toBe(200);
        expect(lookups).toBe(1);
        expect(dialled).toEqual([`93.184.215.14:${site.port}`]);
        // The next request looks the name up again, sees loopback this time,
        // and is refused: nothing is dialled.
        const tunnel = await connectThrough(port, `rebind.example:${site.port}`);
        expect(tunnel.status).toContain(' 403 ');
        expect(lookups).toBe(2);
        expect(dialled).toEqual([`93.184.215.14:${site.port}`]);
        // A tunnel (HTTPS, WebSockets) is pinned the same way: it dials
        // the checked address, never the name.
        lookups = 0;
        const pinned = await connectThrough(port, `rebind.example:${site.port}`);
        expect(pinned.status).toContain(' 200 ');
        expect(lookups).toBe(1);
        expect(dialled).toEqual([`93.184.215.14:${site.port}`, `93.184.215.14:${site.port}`]);
      } finally {
        proxy.stop();
      }
    } finally {
      site.server.close();
    }
  });

  test('a session without network reaches nothing, not even an allowed site', async () => {
    const site = await fixtureSite();
    try {
      await withProxy(
        policy({ network: 'none', allowsLocal: () => true }),
        async () => ['93.184.215.14'],
        async (port, refusals) => {
          expect((await proxiedGet(port, `http://shop.localhost:${site.port}/`)).status).toBe(403);
          expect((await connectThrough(port, 'example.com:443')).status).toContain(' 403 ');
          expect(refusals.every(r => r.reason === 'the agent session has no network')).toBe(true);
        },
      );
    } finally {
      site.server.close();
    }
  });

  test('anything but CONNECT and an absolute-form http request is refused', async () => {
    await withProxy(policy({ allowsLocal: () => true }), noResolver, async port => {
      expect((await proxiedGet(port, '/relative')).status).toBe(400);
      expect((await proxiedGet(port, 'https://example.com/')).status).toBe(400);
      expect((await proxiedGet(port, 'http://user:pw@shop.localhost/')).status).toBe(400);
      expect((await connectThrough(port, 'no-port')).status).toContain(' 400 ');
    });
  });

  test("the host's own network reaches loopback by name, by literal and over a fallback", async () => {
    const site = await fixtureSite();
    try {
      await withProxy(policy({ network: 'host' }), noResolver, async (port, refusals) => {
        // `localhost` names are dialled at 127.0.0.1 and then ::1; the
        // fixture listens on the first. No name is resolved by the proxy.
        for (const host of ['127.0.0.1', 'shop.localhost']) {
          const tunnel = await connectThrough(port, `${host}:${site.port}`);
          expect(tunnel.status, host).toContain(' 200 ');
        }
        expect(refusals).toEqual([]);
      });
    } finally {
      site.server.close();
    }
    expect(
      decideEgress(policy({ network: 'host' }), 'shop.localhost', 80, ['127.0.0.1', '::1']),
    ).toEqual({ admit: true, address: '127.0.0.1', fallbacks: ['::1'] });
  });

  test('a tunnel the host did not admit is refused before any lookup; plain HTTP is not gated', async () => {
    const site = await fixtureSite();
    let lookups = 0;
    const resolver: EgressResolver = async () => {
      lookups += 1;
      return ['127.0.0.1'];
    };
    try {
      await withProxy(
        policy({ network: 'host' }),
        resolver,
        async (port, refusals) => {
          const refused = await connectThrough(port, `127.0.0.1:${site.port}`);
          expect(refused.status).toContain(' 403 ');
          expect(refusals).toEqual([
            {
              host: '127.0.0.1',
              port: site.port,
              url: `https://127.0.0.1:${site.port}`,
              reason: 'no ticket',
            },
          ]);
          const admitted = await connectThrough(port, `admitted.localhost:${site.port}`);
          expect(admitted.status).toContain(' 200 ');
          // An absolute-form request is a web request the request gate
          // already decided; the tunnel gate is for CONNECT only.
          expect((await proxiedGet(port, `http://127.0.0.1:${site.port}/`)).status).toBe(200);
          expect(lookups).toBe(0);
        },
        host => (host === 'admitted.localhost' ? null : 'no ticket'),
      );
    } finally {
      site.server.close();
    }
  });

  test("a running site pack's tunnels stay inside its domains although the session holds a ticket", async () => {
    const site = await fixtureSite();
    let connections = 0;
    site.server.on('connection', () => {
      connections += 1;
    });
    // The session's request gate admitted a request of another instance to
    // the fixture (a ticket), while a pack declaring only shop.localhost runs.
    const tickets = new TunnelTickets();
    tickets.issue(`http://127.0.0.1:${site.port}/`);
    tickets.issue(`https://shop.localhost:${site.port}/`);
    let packPolicy: ReturnType<typeof sitePackPolicy> | undefined = sitePackPolicy(undefined, {
      name: 'tools/shop',
      domains: ['shop.localhost'],
      defaultMode: 'agent',
    });
    try {
      await withProxy(
        policy({ network: 'host' }),
        async () => ['127.0.0.1'],
        async (port, refusals) => {
          const refused = await connectThrough(port, `127.0.0.1:${site.port}`);
          expect(refused.status).toContain(' 403 ');
          expect(refusals).toHaveLength(1);
          expect(refusals[0].reason).toContain('outside the domains site pack tools/shop declares');
          expect(connections).toBe(0);
          // Inside the pack's domains the ticket opens the tunnel.
          const admitted = await connectThrough(port, `shop.localhost:${site.port}`);
          expect(admitted.status).toContain(' 200 ');
          expect(connections).toBe(1);
          // Once the run ends, the ticket alone decides again.
          packPolicy = undefined;
          const after = await connectThrough(port, `127.0.0.1:${site.port}`);
          expect(after.status).toContain(' 200 ');
        },
        (host, tunnelPort) => sessionTunnelRefusal(tickets, packPolicy, host, tunnelPort),
      );
    } finally {
      site.server.close();
    }
  });

  test('check() refuses a URL of another scheme without a lookup', async () => {
    let lookups = 0;
    const proxy = new EgressProxy({
      policy: policy(),
      resolve: async () => {
        lookups += 1;
        return ['93.184.215.14'];
      },
    });
    await proxy.start();
    try {
      expect((await proxy.check('file:///etc/passwd'))?.reason).toContain('not a web URL');
      expect(lookups).toBe(0);
      expect(await proxy.check('https://example.com/')).toBeNull();
      expect(lookups).toBe(1);
    } finally {
      proxy.stop();
    }
  });
});
