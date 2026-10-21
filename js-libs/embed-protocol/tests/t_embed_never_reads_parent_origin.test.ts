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
  NESTING_REFUSAL_CONTROL,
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

/**
 * The embed-side sources the ban applies to.
 *
 * Paths are relative to `src/`, so a file in a subdirectory can be listed. The
 * generated catalog is included rather than exempted: it is data, so it passes
 * trivially, but "generated files are not scanned" is the kind of carve-out
 * that later grows an exception with code in it.
 */
const EMBED_SIDE_FILES = [
  'embed.ts',
  'protocol.ts',
  'framed-reauth.ts',
  'origin-policy.ts',
  'generated/redteam-catalog.ts',
  // M14: the manifest canonicalization grammar and its conformance vectors. The
  // grammar runs on attacker-supplied bytes and must reach the same answer as the
  // Rust transcription, so it has no business reading anything about the frame it
  // is in — and the sweep above is what makes that unwriteable rather than
  // merely true today.
  'manifest.ts',
  'generated/manifest-vectors.ts',
  // The pinned confusable fold table, which is what makes a divergence between
  // the two transcriptions of `skeletonChar` a failing test rather than something
  // a reader has to notice. Data only, and scanned for the same reason the
  // vectors are: a generated file is still a file this package ships.
  'generated/manifest-fold-table.ts',
  // M27 unit 2: the derived character-screen tables — the admitted-character
  // domains, the script property and the whole-domain sweep totals. Data only,
  // and scanned for the reason the completeness guard above exists: this file
  // was added to `src/generated/` and the guard named it before a human did,
  // which is the one shape a hand-transcribed list cannot cover.
  'generated/manifest-screen-tables.ts',
  'manifest-agreement.ts',
  // M21: the BYOS executor's command channel. It is subject to the ban for a
  // sharper reason than the rest of this package: the executor holds a
  // PLAINTEXT provider credential, and its channel is pinned by object identity
  // precisely so it never has to reason about which frame it is in.
  'byos-executor.ts',
];

/**
 * Accesses the embed must never make.
 *
 * Each is a *regex over source text*, deliberately matching the spelling rather
 * than a parsed AST: the point is to make the forbidden idiom unwriteable, and
 * an author who works around the regex has had to do so deliberately.
 *
 * `sanctionedRoute` (M13, discharging M11 residual 5) is what a violation
 * **report** carries. Most of these accesses have none: reading
 * `window.parent.origin` throws, `document.referrer` is not a security signal,
 * and there is no switch that makes either of them useful. `window.top` is the
 * exception, and the difference is the whole residual: `window.top ===
 * window.parent` is a legal, non-throwing comparison on all three engines, and
 * M11 *declined* it on stated grounds rather than finding it unavailable. A ban
 * that reported a bare violation taught the next author that the signal was
 * forbidden; naming the declined control points them at the switch that
 * declines it, where the reasoning lives and where turning it on has to state
 * which cells it changes.
 */
interface ForbiddenAccess {
  name: string;
  pattern: RegExp;
  /** The declared control that decides this signal, when there is one. */
  sanctionedRoute: string | null;
}

const NESTING_ROUTE = `${NESTING_REFUSAL_CONTROL} — a declared, defaulted-off control. \`window.top === window.parent\` is legal cross-origin and was DECLINED, not found unavailable; turn the control on there (and state which attack cells it changes) rather than reading the property here.`;

const FORBIDDEN_ACCESSES: readonly ForbiddenAccess[] = [
  { name: 'window.parent', pattern: /\bwindow\s*\.\s*parent\b/, sanctionedRoute: null },
  { name: 'window.top', pattern: /\bwindow\s*\.\s*top\b/, sanctionedRoute: NESTING_ROUTE },
  { name: 'self.parent', pattern: /\bself\s*\.\s*parent\b/, sanctionedRoute: null },
  { name: '.parent.origin', pattern: /\.\s*parent\s*\.\s*origin\b/, sanctionedRoute: null },
  { name: '.parent.location', pattern: /\.\s*parent\s*\.\s*location\b/, sanctionedRoute: null },
  { name: '.top.location', pattern: /\.\s*top\s*\.\s*location\b/, sanctionedRoute: NESTING_ROUTE },
  { name: 'parent.postMessage', pattern: /\bparent\s*\.\s*postMessage\b/, sanctionedRoute: null },
  { name: 'document.referrer', pattern: /\bdocument\s*\.\s*referrer\b/, sanctionedRoute: null },
  { name: 'location.ancestorOrigins', pattern: /\bancestorOrigins\b/, sanctionedRoute: null },
  { name: 'frameElement', pattern: /\bframeElement\b/, sanctionedRoute: null },
];

/** What the scanner reports for one violation. */
export interface ScannerViolation {
  name: string;
  sanctionedRoute: string | null;
  message: string;
}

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

/**
 * Every forbidden access found in `source`, as a **report** rather than a bare
 * name (M13).
 *
 * Exported shape so `t_nesting_refusal_is_a_declared_control_not_an_accident`
 * can assert the `window.top` ban names the control, without duplicating the
 * table.
 */
export function scanViolations(source: string): ScannerViolation[] {
  const code = stripComments(source);
  return FORBIDDEN_ACCESSES.filter(access => access.pattern.test(code)).map(access => ({
    name: access.name,
    sanctionedRoute: access.sanctionedRoute,
    message:
      access.sanctionedRoute === null
        ? `${access.name} is banned in embed-side code: a cross-origin child has no trustworthy source for it.`
        : `${access.name} is banned in embed-side code. The sanctioned route is ${access.sanctionedRoute}`,
  }));
}

/** Every forbidden access found in `source`, by name. */
function scan(source: string): string[] {
  return scanViolations(source).map(violation => violation.name);
}

/** Every `.ts` file under `dir`, as a path relative to `dir`. */
function walk(dir: string, prefix = ''): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const relative = prefix === '' ? entry.name : `${prefix}/${entry.name}`;
    if (entry.isDirectory()) {
      out.push(...walk(join(dir, entry.name), relative));
    } else if (entry.name.endsWith('.ts')) {
      out.push(relative);
    }
  }
  return out;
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
    //
    // The walk is RECURSIVE (M13). It was `readdirSync(SRC)` — one level — and
    // M13 added `src/generated/`, which a one-level walk would have skipped
    // silently. "A subdirectory is not scanned" is the same defect as "a file is
    // not scanned", one directory deeper.
    const present = walk(SRC);
    const unscanned = present.filter(
      name => !EMBED_SIDE_FILES.includes(name) && name !== 'index.ts' && name !== 'sdk.ts',
    );
    expect(unscanned).toEqual([]);
    // ...and the walk really does descend, or the assertion above is vacuous.
    expect(present).toContain('generated/redteam-catalog.ts');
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
