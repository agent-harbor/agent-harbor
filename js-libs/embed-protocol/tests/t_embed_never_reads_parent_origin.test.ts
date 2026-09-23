/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * cspell:ignore bfcache unwriteable
 *
 * TPWI **M11** verification: `t_embed_never_reads_parent_origin`.
 *
 * > a static check plus a runtime test assert the embed makes no
 * > `window.parent` origin/location access and relies solely on
 * > `frame-ancestors`.
 *
 * # What is actually being defended
 *
 * A cross-origin child **cannot** read `window.parent.origin` or
 * `window.parent.location` — the access throws a `SecurityError` — and
 * `document.referrer` is not a security signal. So this test is not about a bug
 * that could be exploited today; it is about a **confused deputy a future author
 * would add in good faith**. Code that reads `document.referrer` or
 * `location.ancestorOrigins` and compares it to a registered-origin list *looks*
 * like validation, passes review, and defends nothing — while making the next
 * reviewer believe the embed checks its own embedder. Which sites may frame a
 * client's embed is enforced **only** by the server-set
 * `Content-Security-Policy: frame-ancestors` header.
 *
 * Both halves are needed and neither implies the other:
 *
 * * The **static** half catches a read that exists on a path this test does not
 *   drive (an error handler, a lazily-loaded branch).
 * * The **runtime** half catches a read reached dynamically — `window['par' +
 *   'ent']`, a `Reflect.get`, a destructure — which no source scan can see.
 *
 * The static scanner carries a **positive control**: it is run against a planted
 * fixture and must flag it. A scanner that matched nothing would otherwise pass
 * this file trivially.
 */

import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { JSDOM } from 'jsdom';
import { describe, expect, it } from 'vitest';

import {
  PROTOCOL_VERSION,
  createEmbedChannel,
  type EmbedOriginPolicy,
  type MessagePeer,
} from '../src/index.js';

/**
 * The verified-origin list, as M12 delivers it.
 *
 * M11 passed a bare `readonly string[]`; M12 (M11 residual 1) made it a typed
 * policy whose ABSENT case is distinguishable from an empty list, so every call
 * site is re-spelled. Nothing these tests assert changed.
 */
function originPolicy(verifiedOrigins: readonly string[]): EmbedOriginPolicy {
  return { clientId: 'acme-docs', verifiedOrigins, originPolicyVersion: 1 };
}

const HERE = dirname(fileURLToPath(import.meta.url));
const SRC = join(HERE, '..', 'src');

/** The embed-side sources the ban applies to. */
const EMBED_SIDE_FILES = ['embed.ts', 'protocol.ts', 'framed-reauth.ts', 'origin-policy.ts'];

/**
 * Accesses the embed must never make.
 *
 * Each is a *regex over source text*, deliberately matching the spelling rather
 * than a parsed AST: the point is to make the forbidden idiom unwriteable, and
 * an author who works around the regex has had to do so deliberately.
 */
const FORBIDDEN_ACCESSES: ReadonlyArray<{ name: string; pattern: RegExp }> = [
  { name: 'window.parent', pattern: /\bwindow\s*\.\s*parent\b/ },
  { name: 'window.top', pattern: /\bwindow\s*\.\s*top\b/ },
  { name: 'self.parent', pattern: /\bself\s*\.\s*parent\b/ },
  { name: '.parent.origin', pattern: /\.\s*parent\s*\.\s*origin\b/ },
  { name: '.parent.location', pattern: /\.\s*parent\s*\.\s*location\b/ },
  { name: '.top.location', pattern: /\.\s*top\s*\.\s*location\b/ },
  { name: 'parent.postMessage', pattern: /\bparent\s*\.\s*postMessage\b/ },
  { name: 'document.referrer', pattern: /\bdocument\s*\.\s*referrer\b/ },
  { name: 'location.ancestorOrigins', pattern: /\bancestorOrigins\b/ },
  { name: 'frameElement', pattern: /\bframeElement\b/ },
];

/**
 * Lines that are prose rather than code.
 *
 * The module headers *discuss* `window.parent` at length — that is the whole
 * explanation of why the ban exists — so a scanner that did not strip comments
 * would be unable to distinguish documentation from a violation and would have
 * to be weakened or deleted. Stripping is therefore load-bearing, and the
 * positive control below plants its violation in **code**, not in a comment, so
 * the stripping cannot hide a real finding.
 */
function stripComments(source: string): string {
  return source
    .replace(/\/\*[\s\S]*?\*\//g, '')
    .split('\n')
    .map(line => {
      const trimmed = line.trimStart();
      if (trimmed.startsWith('//') || trimmed.startsWith('*')) return '';
      return line.replace(/\/\/.*$/, '');
    })
    .join('\n');
}

/** Every forbidden access found in `source`. */
function scan(source: string): string[] {
  const code = stripComments(source);
  return FORBIDDEN_ACCESSES.filter(access => access.pattern.test(code)).map(access => access.name);
}

/** A peer that records what was posted to it. */
function recordingPeer(): MessagePeer & { sent: unknown[] } {
  const sent: unknown[] = [];
  return {
    sent,
    postMessage(message: unknown) {
      sent.push(message);
    },
  };
}

describe('t_embed_never_reads_parent_origin', () => {
  // -----------------------------------------------------------------------
  // The static half.
  // -----------------------------------------------------------------------
  it('the scanner flags a planted access (positive control)', () => {
    // If this fails the scanner is inert and the next assertion proves nothing.
    expect(scan('const o = window.parent.origin;')).toContain('window.parent');
    expect(scan('const o = window.parent.origin;')).toContain('.parent.origin');
    expect(scan('if (document.referrer.startsWith(x)) { ok(); }')).toContain('document.referrer');
    expect(scan('const a = location.ancestorOrigins[0];')).toContain('location.ancestorOrigins');
    expect(scan('parent.postMessage(m, "*");')).toContain('parent.postMessage');
    // ...and it does NOT flag the prose that explains the ban, or this file
    // would be unable to document itself.
    expect(scan('// reading window.parent.origin throws a SecurityError')).toEqual([]);
    expect(scan('/* window.parent.location is not readable cross-origin */')).toEqual([]);
    // `event.source` and `event.origin` are legitimate and must not be flagged.
    expect(scan('if (event.origin !== pinned) return; peer.postMessage(m, pinned);')).toEqual([]);
  });

  it('the scanner covers every embed-side source file that exists', () => {
    // A file added to `src/` and forgotten would otherwise be unscanned.
    const present = readdirSync(SRC).filter(name => name.endsWith('.ts'));
    const unscanned = present.filter(
      name => !EMBED_SIDE_FILES.includes(name) && name !== 'index.ts' && name !== 'sdk.ts',
    );
    expect(unscanned).toEqual([]);
  });

  it.each(EMBED_SIDE_FILES)('%s makes no parent/top/referrer access', file => {
    const source = readFileSync(join(SRC, file), 'utf8');
    expect(scan(source)).toEqual([]);
  });

  it('relies solely on frame-ancestors: the embed config exposes no ancestor concept', () => {
    // The embed is configured with the client it was served for, that client's
    // verified origins, and a nonce minter. There is deliberately no
    // "allowedAncestors", "expectedParentOrigin" or "topOrigin" input, because
    // a cross-origin child has no trustworthy source for one.
    const source = readFileSync(join(SRC, 'embed.ts'), 'utf8');
    const code = stripComments(source);
    for (const forbidden of [
      'allowedAncestors',
      'expectedParentOrigin',
      'parentOrigin',
      'topOrigin',
      'ancestorOrigin',
    ]) {
      expect(code).not.toContain(forbidden);
    }
    // ...and the thing it DOES rely on is named in the file, so the reasoning
    // travels with the code.
    expect(source).toContain('frame-ancestors');
  });

  // -----------------------------------------------------------------------
  // The runtime half.
  // -----------------------------------------------------------------------
  it('completes a full channel lifecycle against a window whose parent and top THROW', () => {
    const dom = new JSDOM('<!doctype html><html><body></body></html>', {
      pretendToBeVisual: true,
    });
    const hostileWindow = dom.window;

    // Make every forbidden access a hard failure, the way a real cross-origin
    // read would be. `document.referrer` is made to throw as well: it does not
    // throw in a browser, but making it throw here is what turns "we do not use
    // it" into a test result.
    let touched: string | undefined;
    const trap = (name: string) => () => {
      touched = name;
      throw new Error(`SecurityError: blocked a frame from accessing ${name}`);
    };
    const trapped: string[] = [];
    for (const [holder, property, label] of [
      [hostileWindow, 'parent', 'window.parent'],
      [hostileWindow, 'top', 'window.top'],
      [hostileWindow, 'frameElement', 'window.frameElement'],
      [hostileWindow.document, 'referrer', 'document.referrer'],
      // `ancestorOrigins` does not exist in jsdom at all; trapping it turns a
      // reach for it into a failure rather than an `undefined`.
      [hostileWindow.location, 'ancestorOrigins', 'location.ancestorOrigins'],
    ] as Array<[object, string, string]>) {
      try {
        Object.defineProperty(holder, property, { configurable: true, get: trap(label) });
        trapped.push(label);
      } catch {
        // Some of these are non-configurable in jsdom (`window.top` is). That is
        // a limitation of the fixture, not of the property under test, so it is
        // recorded rather than swallowed: the assertion below requires the two
        // that matter most to have been trapped, and the static half covers the
        // rest.
      }
    }
    expect(trapped).toContain('window.parent');
    expect(trapped).toContain('document.referrer');
    expect(trapped).toContain('location.ancestorOrigins');

    const peer = recordingPeer();
    const drops: string[] = [];
    const channel = createEmbedChannel({
      clientId: 'acme-docs',
      originPolicy: originPolicy(['https://app.example.com']),
      mintEmbedNonce: () => 'embed-nonce-1',
      observer: { onDrop: reason => drops.push(reason) },
    });

    // Attach to the hostile window's real event plumbing: the listener is
    // installed and invoked by jsdom, not called directly, so the code runs in
    // the same shape it would in a browser.
    const detach = channel.listen(hostileWindow as unknown as Parameters<typeof channel.listen>[0]);

    const deliver = (event: { origin: string; source: MessagePeer | null; data: unknown }) => {
      const message = new hostileWindow.Event('message') as unknown as Record<string, unknown>;
      message['origin'] = event.origin;
      message['source'] = event.source;
      message['data'] = event.data;
      hostileWindow.dispatchEvent(message as unknown as Event);
    };

    // 1. An init from an UNREGISTERED origin: dropped, no ready, no throw.
    deliver({
      origin: 'https://evil.test',
      source: peer,
      data: {
        type: 'ah.init',
        channel_id: 'channel-1',
        client_id: 'acme-docs',
        protocol_version: PROTOCOL_VERSION,
      },
    });
    expect(peer.sent).toHaveLength(0);

    // 2. The real handshake.
    deliver({
      origin: 'https://app.example.com',
      source: peer,
      data: {
        type: 'ah.init',
        channel_id: 'channel-1',
        client_id: 'acme-docs',
        protocol_version: PROTOCOL_VERSION,
      },
    });
    expect(peer.sent).toHaveLength(1);
    expect(channel.currentState()).toBe('open');

    // 3. Traffic, a hostile message, a response, and a teardown.
    for (const requestId of [1, 2, 3]) {
      deliver({
        origin: 'https://app.example.com',
        source: peer,
        data: {
          type: 'ah.request',
          channel_id: 'channel-1',
          client_id: 'acme-docs',
          protocol_version: PROTOCOL_VERSION,
          request_id: requestId,
          method: 'mcp.frame',
          params: {},
        },
      });
    }
    deliver({ origin: 'https://evil.test', source: recordingPeer(), data: { type: 'ah.request' } });
    channel.respond(1, true, {});
    channel.noteLifecycle('bfcache_restore');
    detach();

    // Nothing reached for a parent property at any point.
    expect(touched).toBeUndefined();
    expect(channel.acceptedMessages()).toHaveLength(4);
    expect(channel.currentState()).toBe('closed');

    // NEGATIVE CONTROL for the trap itself: the traps really do fire, so
    // `touched === undefined` above is evidence and not a broken fixture.
    expect(() => hostileWindow.parent).toThrow(/SecurityError/);
    expect(touched).toBe('window.parent');
    touched = undefined;
    expect(() => hostileWindow.document.referrer).toThrow(/SecurityError/);
    expect(touched).toBe('document.referrer');
  });

  it('handshakes even when parent and top are absent entirely', () => {
    // A window with no `parent` at all — the shape a worker-like or detached
    // context has. Code that merely guarded `if (window.parent)` would still be
    // reading it; code that never mentions it does not care.
    const peer = recordingPeer();
    const channel = createEmbedChannel({
      clientId: 'acme-docs',
      originPolicy: originPolicy(['https://app.example.com']),
      mintEmbedNonce: () => 'n',
    });
    expect(
      channel.handleMessage({
        origin: 'https://app.example.com',
        source: peer,
        data: {
          type: 'ah.init',
          channel_id: 'channel-1',
          client_id: 'acme-docs',
          protocol_version: PROTOCOL_VERSION,
        },
      }),
    ).toBe(true);
    expect(peer.sent).toHaveLength(1);
  });
});
