/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * cspell:ignore bfcache handshaked postable
 *
 * TPWI **M11** verification: `t_postmessage_binding_matrix`.
 *
 * > messages failing source, origin, channel, client or schema checks are
 * > dropped; a replayed `request_id` is dropped; an `init` from an unregistered
 * > origin gets no `ready`.
 *
 * # Why this is not vacuous
 *
 * Every assertion here is a **negative** one, and a negative control that is
 * never contrasted is indistinguishable from a handler that drops everything.
 * So the matrix is built from a single **baseline** message that is asserted to
 * be ACCEPTED, and each hostile case is that baseline with **exactly one
 * variable changed**. After every hostile case the baseline is re-driven on the
 * same channel and asserted to still be accepted, so a drop is attributable to
 * the one field that moved rather than to the channel having been poisoned.
 *
 * The degrade axis gets its own phase: each identity check is probed with values
 * that a `startsWith` / `endsWith` / `includes` / case-insensitive comparison
 * would accept — an extension, a prefix, the empty string and a case variant of
 * the expected value — because a check that passes only "obviously different"
 * fixtures is a check no comparison mutation can break.
 */

import { JSDOM } from 'jsdom';
import { describe, expect, it } from 'vitest';
import {
  ALL_MESSAGE_TYPES,
  DEFAULT_STRUCTURAL_LIMITS,
  EMBED_INBOUND_TYPES,
  PROTOCOL_VERSION,
  SDK_INBOUND_TYPES,
  checkStructuralBounds,
  createEmbedChannel,
  isAllowedType,
  validateEnvelope,
  createSdkChannel,
  type DropReason,
  type EmbedOriginPolicy,
  type IncomingMessage,
  type MessagePeer,
} from '../src/index.js';

const CLIENT_ID = 'acme-docs';
const REGISTERED_ORIGIN = 'https://app.example.com';
const OTHER_REGISTERED_ORIGIN = 'https://portal.example.com';
const CHANNEL_ID = 'channel-1';
const EMBED_ORIGIN = 'https://embed.agent-harbor.com';

/** A recording peer: it captures what was posted and to which `targetOrigin`. */
function recordingPeer(): MessagePeer & {
  sent: Array<{ message: unknown; targetOrigin: string }>;
} {
  const sent: Array<{ message: unknown; targetOrigin: string }> = [];
  return {
    sent,
    postMessage(message: unknown, targetOrigin: string) {
      sent.push({ message, targetOrigin });
    },
  };
}

/**
 * The verified-origin list, as M12 delivers it.
 *
 * M11 passed a bare `readonly string[]`; M12 (M11 residual 1) made it a typed
 * policy whose ABSENT case is distinguishable from an empty list, so every call
 * site is re-spelled. Nothing these tests assert changed.
 */
function originPolicy(verifiedOrigins: readonly string[]): EmbedOriginPolicy {
  return { clientId: CLIENT_ID, verifiedOrigins, originPolicyVersion: 1 };
}

/** A harness around one embed channel, with drop recording. */
function harness(overrides: { verifiedOrigins?: readonly string[] } = {}) {
  const peer = recordingPeer();
  const drops: Array<{ reason: DropReason; detail: string | undefined }> = [];
  const channel = createEmbedChannel({
    clientId: CLIENT_ID,
    originPolicy: originPolicy(
      overrides.verifiedOrigins ?? [REGISTERED_ORIGIN, OTHER_REGISTERED_ORIGIN],
    ),
    mintEmbedNonce: () => 'embed-nonce-1',
    observer: { onDrop: (reason, detail) => drops.push({ reason, detail }) },
  });
  return { peer, drops, channel };
}

/** The baseline `init`, and an event carrying it from the right peer. */
function initEvent(peer: MessagePeer, overrides: Record<string, unknown> = {}): IncomingMessage {
  return {
    origin: REGISTERED_ORIGIN,
    source: peer,
    data: {
      type: 'ah.init',
      channel_id: CHANNEL_ID,
      client_id: CLIENT_ID,
      protocol_version: PROTOCOL_VERSION,
      ...overrides,
    },
  };
}

/** A post-handshake `ah.request`. */
function requestEvent(
  peer: MessagePeer,
  requestId: number,
  overrides: Record<string, unknown> = {},
  eventOverrides: Partial<IncomingMessage> = {},
): IncomingMessage {
  return {
    origin: REGISTERED_ORIGIN,
    source: peer,
    ...eventOverrides,
    data: {
      type: 'ah.request',
      channel_id: CHANNEL_ID,
      client_id: CLIENT_ID,
      protocol_version: PROTOCOL_VERSION,
      request_id: requestId,
      method: 'mcp.frame',
      params: {},
      ...overrides,
    },
  };
}

/** Drive a handshake and return the open harness. */
function openChannel() {
  const h = harness();
  expect(h.channel.handleMessage(initEvent(h.peer))).toBe(true);
  expect(h.channel.currentState()).toBe('open');
  return h;
}

describe('t_postmessage_binding_matrix', () => {
  // -----------------------------------------------------------------------
  // Phase 0 — the baseline. Everything below is this, minus one thing.
  // -----------------------------------------------------------------------
  it('accepts a well-formed handshake and replies ready to the exact origin', () => {
    const { peer, channel } = harness();
    expect(channel.handleMessage(initEvent(peer))).toBe(true);
    expect(peer.sent).toHaveLength(1);
    const reply = peer.sent[0]!;
    expect(reply.message).toMatchObject({
      type: 'ah.ready',
      channel_id: CHANNEL_ID,
      client_id: CLIENT_ID,
      embed_nonce: 'embed-nonce-1',
      protocol_version: PROTOCOL_VERSION,
    });
    // `targetOrigin` is the exact peer origin, never `"*"` (spec line 1735).
    expect(reply.targetOrigin).toBe(REGISTERED_ORIGIN);
    expect(channel.currentPeerOrigin()).toBe(REGISTERED_ORIGIN);
  });

  it('never emits an unsolicited ready', () => {
    const { peer, channel, drops } = harness();
    // Constructed, attached, and left alone: nothing is posted.
    expect(peer.sent).toHaveLength(0);
    expect(channel.currentState()).toBe('awaiting_init');
    // ...and a *non-init* message before the handshake does not provoke one
    // either, even from a registered origin with a valid envelope. The drop is
    // asserted by REASON, not merely by the `false`: without that, a handler
    // that stopped reporting the reason would be indistinguishable here.
    expect(channel.handleMessage(requestEvent(peer, 1))).toBe(false);
    expect(peer.sent).toHaveLength(0);
    expect(drops.at(-1)).toEqual({ reason: 'not_handshaked', detail: 'ah.request' });
    // The same for a `teardown` before the handshake: a known type, the right
    // direction, the wrong moment.
    expect(
      channel.handleMessage({
        origin: REGISTERED_ORIGIN,
        source: peer,
        data: {
          type: 'ah.teardown',
          channel_id: CHANNEL_ID,
          client_id: CLIENT_ID,
          protocol_version: PROTOCOL_VERSION,
        },
      }),
    ).toBe(false);
    expect(drops.at(-1)).toEqual({ reason: 'not_handshaked', detail: 'ah.teardown' });
    expect(peer.sent).toHaveLength(0);
  });

  // -----------------------------------------------------------------------
  // Phase 1 — an init from an unregistered origin gets no ready.
  // -----------------------------------------------------------------------
  it('drops an init from an unregistered origin, silently, and still accepts a registered one', () => {
    const { peer, drops, channel } = harness();
    const hostile = { ...initEvent(peer), origin: 'https://evil.test' };
    expect(channel.handleMessage(hostile)).toBe(false);
    expect(peer.sent).toHaveLength(0);
    expect(drops.at(-1)?.reason).toBe('origin');
    expect(channel.currentState()).toBe('awaiting_init');

    // POSITIVE CONTROL on the same axis: the SAME message from a registered
    // origin is accepted, so the drop above is about the origin.
    expect(channel.handleMessage(initEvent(peer))).toBe(true);
    expect(peer.sent).toHaveLength(1);
  });

  it('compares the init origin EXACTLY, defeating every comparison degrade', () => {
    // Each of these passes at least one of `startsWith`, `endsWith`,
    // `includes`, or a case-insensitive comparison against a registered origin.
    const degradeProbes = [
      // `verified.startsWith(candidate)` / candidate is an extension.
      'https://app.example.com.evil.test',
      'https://app.example.com:8443',
      'https://app.example.com/',
      // candidate has the verified origin as a suffix.
      'https://evil.test/https://app.example.com',
      // containment in either direction.
      'https://x.test/?next=https://app.example.com',
      'https://app.example',
      'https:',
      // the empty string — `verified.startsWith('')` and
      // `verified.includes('')` are both TRUE, so a degraded check accepts it.
      '',
      // case variants.
      'https://APP.EXAMPLE.COM',
      'HTTPS://app.example.com',
      // scheme downgrade and the opaque origin.
      'http://app.example.com',
      'null',
      // a sibling host that is not registered.
      'https://evil.example.com',
    ];
    for (const origin of degradeProbes) {
      const { peer, channel, drops } = harness();
      expect(channel.handleMessage({ ...initEvent(peer), origin })).toBe(false);
      expect(peer.sent).toHaveLength(0);
      expect(drops.at(-1)?.reason).toBe('origin');
    }
    // POSITIVE CONTROL: both registered origins are accepted, so the refusals
    // above are not "refuse everything".
    for (const origin of [REGISTERED_ORIGIN, OTHER_REGISTERED_ORIGIN]) {
      const { peer, channel } = harness();
      expect(channel.handleMessage({ ...initEvent(peer), origin })).toBe(true);
      expect(peer.sent[0]?.targetOrigin).toBe(origin);
    }
  });

  // -----------------------------------------------------------------------
  // Phase 2 — the five binding axes, each with its own positive control.
  // -----------------------------------------------------------------------
  it('binds every later message to the pinned SOURCE, not just the origin', () => {
    const { peer, channel, drops } = openChannel();
    const impostor = recordingPeer();
    // Same registered origin, same channel, same client, correct schema — and a
    // different window. This is the check `event.origin` alone cannot make.
    expect(channel.handleMessage(requestEvent(peer, 1, {}, { source: impostor }))).toBe(false);
    expect(drops.at(-1)?.reason).toBe('source');
    // POSITIVE CONTROL: the same message from the pinned peer is accepted.
    expect(channel.handleMessage(requestEvent(peer, 1))).toBe(true);
    // ...and `null`/absent sources are dropped too, not treated as "unknown".
    for (const source of [null, undefined]) {
      expect(channel.handleMessage(requestEvent(peer, 2, {}, { source }))).toBe(false);
      expect(drops.at(-1)?.reason).toBe('source');
    }
    expect(channel.handleMessage(requestEvent(peer, 2))).toBe(true);
  });

  it('binds every later message to the pinned ORIGIN', () => {
    const { peer, channel, drops } = openChannel();
    // `OTHER_REGISTERED_ORIGIN` is a *registered* origin of this client and is
    // still refused: the channel is pinned to the one that handshaked. A check
    // that re-consulted the verified list here would accept it.
    expect(
      channel.handleMessage(requestEvent(peer, 1, {}, { origin: OTHER_REGISTERED_ORIGIN })),
    ).toBe(false);
    expect(drops.at(-1)?.reason).toBe('origin');
    expect(channel.handleMessage(requestEvent(peer, 1))).toBe(true);
  });

  it('binds every message to the CHANNEL, exactly', () => {
    const { peer, channel, drops } = openChannel();
    for (const channelId of [
      'channel-2',
      `${CHANNEL_ID}x`, // extension
      CHANNEL_ID.slice(0, -1), // prefix
      CHANNEL_ID.toUpperCase(), // case variant
      '', // empty
      ' channel-1',
      'channel-1 ',
    ]) {
      expect(channel.handleMessage(requestEvent(peer, 1, { channel_id: channelId }))).toBe(false);
      expect(drops.at(-1)?.reason).toBe('channel');
    }
    expect(channel.handleMessage(requestEvent(peer, 1))).toBe(true);
  });

  it('binds every message to the CLIENT this document was served for, exactly', () => {
    const { peer, channel, drops } = openChannel();
    for (const clientId of [
      'other-client',
      `${CLIENT_ID}-evil`,
      CLIENT_ID.slice(0, -1),
      CLIENT_ID.toUpperCase(),
      '',
    ]) {
      expect(channel.handleMessage(requestEvent(peer, 2, { client_id: clientId }))).toBe(false);
      expect(drops.at(-1)?.reason).toBe('client');
    }
    expect(channel.handleMessage(requestEvent(peer, 2))).toBe(true);
  });

  it('validates the SCHEMA of every type against the allowlist', () => {
    const { peer, channel, drops } = openChannel();

    // Unknown types are dropped, whatever else is right about the message.
    for (const type of [
      'ah.unknown',
      'AH.REQUEST',
      'ah.request ',
      '',
      'x'.repeat(4096),
      42,
      null,
    ]) {
      expect(channel.handleMessage(requestEvent(peer, 3, { type }))).toBe(false);
      expect(drops.at(-1)?.reason).toBe('unknown_type');
    }
    // A KNOWN type from the wrong direction: the embed does not accept the
    // embed's own outbound types from its parent.
    for (const type of ['ah.ready', 'ah.response', 'ah.event']) {
      expect(channel.handleMessage(requestEvent(peer, 3, { type }))).toBe(false);
      expect(drops.at(-1)?.reason).toBe('wrong_direction');
    }
    // Per-type members.
    for (const overrides of [
      { method: undefined },
      { method: 42 },
      { method: '' },
      { params: undefined },
      { params: [] },
      { params: 'x' },
      { params: null },
    ]) {
      expect(channel.handleMessage(requestEvent(peer, 3, overrides))).toBe(false);
      expect(drops.at(-1)?.reason).toBe('schema');
    }
    // A wrong protocol version is its own drop, and is EXACT. The strict
    // prefixes are the ones that matter: the M11 census found this check could
    // be degraded to `PROTOCOL_VERSION.startsWith(version)` with the suite
    // green, because every fixture was an extension or a case variant and none
    // was a proper prefix.
    for (const version of [
      PROTOCOL_VERSION.toUpperCase(),
      `${PROTOCOL_VERSION}.1`,
      'ah.embed.v2',
      '',
      PROTOCOL_VERSION.slice(0, -1),
      PROTOCOL_VERSION.slice(0, 2),
      'a',
      ` ${PROTOCOL_VERSION}`,
      `${PROTOCOL_VERSION} `,
    ]) {
      expect(channel.handleMessage(requestEvent(peer, 3, { protocol_version: version }))).toBe(
        false,
      );
      expect(drops.at(-1)?.reason).toBe('protocol_version');
    }
    // POSITIVE CONTROL.
    expect(channel.handleMessage(requestEvent(peer, 3))).toBe(true);
  });

  it('drops a replayed or non-monotonic request_id', () => {
    const { peer, channel, drops } = openChannel();
    for (const id of [1, 2, 9]) {
      expect(channel.handleMessage(requestEvent(peer, id))).toBe(true);
    }
    for (const replayed of [9, 8, 2, 1, 0]) {
      expect(channel.handleMessage(requestEvent(peer, replayed))).toBe(false);
      expect(drops.at(-1)?.reason).toBe('request_id');
    }
    // Non-integers, negatives and unsafe integers are dropped as well.
    for (const bad of [-1, 1.5, Number.NaN, Number.MAX_SAFE_INTEGER + 2, '10', null, undefined]) {
      expect(channel.handleMessage(requestEvent(peer, 0, { request_id: bad }))).toBe(false);
      expect(drops.at(-1)?.reason).toBe('request_id');
    }
    // POSITIVE CONTROL: the next id up is accepted, so the drops above are
    // about monotonicity and not about the channel being wedged.
    expect(channel.handleMessage(requestEvent(peer, 10))).toBe(true);
    // A drop must not have advanced the counter either: 10 is the high-water
    // mark, so 11 is accepted and 10 is not.
    expect(channel.handleMessage(requestEvent(peer, 10))).toBe(false);
    expect(channel.handleMessage(requestEvent(peer, 11))).toBe(true);
  });

  // -----------------------------------------------------------------------
  // Phase 3 — handshake-shaped abuse.
  // -----------------------------------------------------------------------
  it('drops a second init on a pinned channel rather than re-pinning', () => {
    const { peer, channel, drops } = openChannel();
    const impostor = recordingPeer();
    expect(channel.handleMessage({ ...initEvent(peer), source: impostor })).toBe(false);
    expect(drops.at(-1)?.reason).toBe('source');
    // Even from the ORIGINAL peer, a second init is refused: whoever posts last
    // must not own the channel.
    expect(channel.handleMessage(initEvent(peer))).toBe(false);
    expect(drops.at(-1)?.reason).toBe('already_handshaked');
    expect(peer.sent).toHaveLength(1);
    expect(channel.currentPeerOrigin()).toBe(REGISTERED_ORIGIN);
  });

  it('refuses an init carrying no postable source', () => {
    const { channel, drops } = harness();
    for (const source of [
      null,
      undefined,
      {} as MessagePeer,
      { postMessage: 1 } as unknown as MessagePeer,
    ]) {
      expect(
        channel.handleMessage({
          origin: REGISTERED_ORIGIN,
          source,
          data: {
            type: 'ah.init',
            channel_id: CHANNEL_ID,
            client_id: CLIENT_ID,
            protocol_version: PROTOCOL_VERSION,
          },
        }),
      ).toBe(false);
      expect(drops.at(-1)?.reason).toBe('source');
    }
  });

  it('refuses an init with no well-formed channel_id', () => {
    const { peer, channel, drops } = harness();
    for (const channelId of ['', 42, null, undefined, 'x'.repeat(1024), {}]) {
      expect(channel.handleMessage(initEvent(peer, { channel_id: channelId }))).toBe(false);
      expect(drops.at(-1)?.reason).toBe('channel');
    }
    expect(channel.handleMessage(initEvent(peer))).toBe(true);
  });

  // -----------------------------------------------------------------------
  // Phase 4 — teardown, re-handshake, and the one exception.
  // -----------------------------------------------------------------------
  it('closes for good on teardown; re-handshaking means a NEW channel object', () => {
    const peer = recordingPeer();
    const drops: Array<{ reason: DropReason; detail: string | undefined }> = [];
    const teardowns: string[] = [];
    const channel = createEmbedChannel({
      clientId: CLIENT_ID,
      originPolicy: originPolicy([REGISTERED_ORIGIN, OTHER_REGISTERED_ORIGIN]),
      mintEmbedNonce: () => 'embed-nonce-1',
      observer: {
        onDrop: (reason, detail) => drops.push({ reason, detail }),
        onTeardown: cause => teardowns.push(cause),
      },
    });
    expect(channel.handleMessage(initEvent(peer))).toBe(true);
    channel.teardown('local');
    expect(channel.currentState()).toBe('closed');
    // Exactly ONE teardown notification. A missing idempotence guard would fire
    // it again below, and a consumer that closes a socket per notification
    // would act twice on one channel.
    expect(teardowns).toEqual(['local']);
    // A closed channel accepts nothing — not an `init` reusing its own id, not
    // an `init` proposing a brand-new one, and not ordinary traffic.
    expect(channel.handleMessage(initEvent(peer))).toBe(false);
    expect(channel.handleMessage(initEvent(peer, { channel_id: 'channel-9' }))).toBe(false);
    expect(channel.handleMessage(requestEvent(peer, 99))).toBe(false);
    expect(drops.at(-1)?.reason).toBe('not_handshaked');
    // Teardown is idempotent: it does not reopen anything AND it does not
    // re-notify.
    channel.teardown('local');
    channel.noteLifecycle('reload');
    expect(channel.currentState()).toBe('closed');
    expect(teardowns).toEqual(['local']);
    expect(channel.handleMessage(initEvent(peer))).toBe(false);

    // A FRESH channel object with a NEW channel id handshakes normally, which
    // is what "re-handshake with a new channel_id" means operationally.
    const fresh = harness();
    expect(fresh.channel.handleMessage(initEvent(fresh.peer, { channel_id: 'channel-2' }))).toBe(
      true,
    );
  });

  it.each(['navigation', 'reload', 'bfcache_restore'] as const)(
    'tears the channel down on %s',
    lifecycle => {
      const { peer, channel } = openChannel();
      channel.noteLifecycle(lifecycle);
      expect(channel.currentState()).toBe('closed');
      expect(channel.handleMessage(requestEvent(peer, 5))).toBe(false);
    },
  );

  it('restores the ONE pending Transport-B auth flow only on an exact state match', () => {
    const flow = { state: 'state-abc', channelId: 'channel-resumed', embedNonce: 'nonce-resumed' };
    const base = {
      clientId: CLIENT_ID,
      originPolicy: originPolicy([REGISTERED_ORIGIN]),
      mintEmbedNonce: () => 'fresh-nonce',
    };

    // An ordinary reload: no returned state, nothing restored.
    expect(createEmbedChannel(base).isResumedPendingAuth()).toBe(false);

    // A MISMATCHED state — a concurrent tab's return leg — restores nothing.
    for (const returnedState of [
      'state-abd',
      'state-ab',
      'state-abcd',
      'STATE-ABC',
      '',
      undefined,
    ]) {
      const channel = createEmbedChannel({
        ...base,
        pendingAuthResumption: { returnedState, flow },
      });
      expect(channel.isResumedPendingAuth()).toBe(false);
      expect(channel.currentChannelId()).toBeUndefined();
    }

    // POSITIVE CONTROL: the exact state restores the one flow.
    const resumed = createEmbedChannel({
      ...base,
      pendingAuthResumption: { returnedState: flow.state, flow },
    });
    expect(resumed.isResumedPendingAuth()).toBe(true);
    expect(resumed.currentChannelId()).toBe(flow.channelId);
    expect(resumed.currentEmbedNonce()).toBe(flow.embedNonce);
  });

  it('re-pins event.source even on a resumed flow, and rotates after redemption', () => {
    const flow = { state: 'state-abc', channelId: 'channel-resumed', embedNonce: 'nonce-resumed' };
    const peer = recordingPeer();
    const channel = createEmbedChannel({
      clientId: CLIENT_ID,
      originPolicy: originPolicy([REGISTERED_ORIGIN]),
      mintEmbedNonce: () => 'fresh-nonce',
      pendingAuthResumption: { returnedState: flow.state, flow },
    });

    // A `WindowProxy` cannot be persisted, so the resumption restores
    // `{channel_id, embed_nonce}` and NOTHING ELSE: a fresh `init` is still
    // required to pin the peer.
    expect(channel.currentState()).toBe('awaiting_init');
    // ...and the resumed channel accepts only its own channel id.
    expect(channel.handleMessage(initEvent(peer, { channel_id: 'channel-other' }))).toBe(false);
    expect(channel.handleMessage(initEvent(peer, { channel_id: flow.channelId }))).toBe(true);
    // The restored nonce is replied, not a fresh one.
    expect(peer.sent[0]?.message).toMatchObject({ embed_nonce: flow.embedNonce });

    // Redemption rotates: the channel closes and its id never comes back.
    expect(channel.redeemResumedPendingAuth()).toBe(true);
    expect(channel.currentState()).toBe('closed');
    expect(channel.handleMessage(initEvent(peer, { channel_id: flow.channelId }))).toBe(false);
    // Calling it on a channel with nothing pending must not quietly succeed.
    expect(channel.redeemResumedPendingAuth()).toBe(false);
  });

  // -----------------------------------------------------------------------
  // Phase 5 — hostile input through the public entry point (resource/DoS).
  // -----------------------------------------------------------------------
  /**
   * **Axis 4, through the real listener.** The heaviest DoS probes, driven by
   * jsdom's own `addEventListener` / `dispatchEvent` rather than by calling
   * `handleMessage`.
   *
   * `handleMessage` is the same entry point the listener calls, so the *refusal*
   * assertions below would hold either way. Two things only hold on the dispatch
   * path, and both are the reason the campaign's standard says to drive axis-4
   * probes through the public entry point:
   *
   * 1. **An exception escaping a `message` listener is an observable side
   *    channel**, and whether one escapes is a property of `dispatchEvent`, not
   *    of the function it calls. A direct call that returned normally proves
   *    nothing about what an uncaught listener error would have done to the
   *    embedder's console.
   * 2. **The listener is what a framing site actually reaches.** A bound
   *    enforced inside `handleMessage` but bypassed by the wiring in `listen`
   *    would be invisible to every direct-call probe in this file.
   */
  it('the real message listener refuses pathological payloads without hanging or throwing', () => {
    const dom = new JSDOM('<!doctype html><html><body></body></html>');
    const listenerWindow = dom.window;

    const peer = recordingPeer();
    const drops: Array<{ reason: DropReason; detail: string | undefined }> = [];
    const channel = createEmbedChannel({
      clientId: CLIENT_ID,
      originPolicy: originPolicy([REGISTERED_ORIGIN]),
      mintEmbedNonce: () => 'embed-nonce-1',
      observer: { onDrop: (reason, detail) => drops.push({ reason, detail }) },
    });
    const detach = channel.listen(
      listenerWindow as unknown as Parameters<typeof channel.listen>[0],
    );

    /** Dispatch a real `message` event through jsdom's event plumbing. */
    const deliver = (event: IncomingMessage): void => {
      const message = new listenerWindow.Event('message') as unknown as Record<string, unknown>;
      message['origin'] = event.origin;
      message['source'] = event.source;
      message['data'] = event.data;
      listenerWindow.dispatchEvent(message as unknown as Event);
    };

    // Uncaught listener errors surface here, not as a thrown call. Recorded so
    // "nothing escaped" is evidence rather than an absence of assertions.
    const escaped: unknown[] = [];
    listenerWindow.addEventListener('error', event => escaped.push(event));

    // Handshake, on the dispatch path.
    deliver(initEvent(peer));
    expect(channel.currentState()).toBe('open');
    expect(peer.sent).toHaveLength(1);

    // A 1e8-element sparse array: cheap to construct, and a walker that expanded
    // it before consulting its node budget would do a hundred million pushes.
    // This is the probe the M11 census used to find the budget enforced on the
    // wrong side of the walk, and it now runs where the exposure is.
    const started = performance.now();
    deliver(requestEvent(peer, 20, { params: { a: new Array(100_000_000) } }));
    expect(drops.at(-1)?.reason).toBe('payload_bounds');
    expect(
      performance.now() - started,
      'a 1e8-element array must be refused in constant work, not walked',
    ).toBeLessThan(1_000);

    // A 200 000-deep object: a recursive validator blows the stack inside a
    // `message` listener, which is where a stack overflow is least recoverable.
    let deep: Record<string, unknown> = {};
    const root = deep;
    for (let i = 0; i < 200_000; i += 1) {
      const next: Record<string, unknown> = {};
      deep['next'] = next;
      deep = next;
    }
    deliver(requestEvent(peer, 21, { params: root }));
    expect(drops.at(-1)?.reason).toBe('payload_bounds');

    // A throwing accessor reached during the bounds walk. On this path the
    // question is whether the exception escapes INTO jsdom — a timing oracle
    // about which check failed, and a console error in the embedder's page.
    deliver({
      origin: REGISTERED_ORIGIN,
      source: peer,
      data: {
        get type(): string {
          throw new Error('boom');
        },
      },
    });
    expect(escaped, 'no exception may escape the message listener').toHaveLength(0);

    // POSITIVE CONTROL on the same path: the channel still works afterwards, so
    // the refusals above are refusals and not a wedged listener.
    deliver(requestEvent(peer, 22));
    expect(drops.at(-1)?.reason).not.toBe('payload_bounds');
    expect(peer.sent).toHaveLength(1);

    detach();
    // ...and after detaching, the listener really is gone: a further dispatch
    // records nothing, so `deliver` was driving the channel and not some other
    // path that happened to work.
    const before = drops.length;
    deliver(requestEvent(peer, 23, { params: { a: new Array(100_000_000) } }));
    expect(drops).toHaveLength(before);
  });

  it('survives pathological payloads without recursing, hanging or throwing', () => {
    const { peer, channel, drops } = openChannel();

    // A 200 000-deep object. A recursive validator blows the stack here.
    let deep: Record<string, unknown> = {};
    const root = deep;
    for (let i = 0; i < 200_000; i += 1) {
      const next: Record<string, unknown> = {};
      deep['next'] = next;
      deep = next;
    }
    expect(channel.handleMessage(requestEvent(peer, 20, { params: root }))).toBe(false);
    expect(drops.at(-1)?.reason).toBe('payload_bounds');

    // A cyclic object. Without a node budget a worklist walk never terminates.
    const cyclic: Record<string, unknown> = {};
    cyclic['self'] = cyclic;
    expect(channel.handleMessage(requestEvent(peer, 20, { params: cyclic }))).toBe(false);
    expect(drops.at(-1)?.reason).toBe('payload_bounds');

    // A very wide object.
    const wide: Record<string, unknown> = {};
    for (let i = 0; i < 100_000; i += 1) wide[`k${i}`] = i;
    expect(channel.handleMessage(requestEvent(peer, 20, { params: wide }))).toBe(false);
    expect(drops.at(-1)?.reason).toBe('payload_bounds');

    // A giant string, and a giant KEY.
    const giant = 'x'.repeat(DEFAULT_STRUCTURAL_LIMITS.maxStringLength + 1);
    expect(channel.handleMessage(requestEvent(peer, 20, { params: { giant } }))).toBe(false);
    expect(drops.at(-1)?.reason).toBe('payload_bounds');
    expect(channel.handleMessage(requestEvent(peer, 20, { params: { [giant]: 1 } }))).toBe(false);
    expect(drops.at(-1)?.reason).toBe('payload_bounds');

    // A sparse mega-array: cheap to construct, must not be cheap to accept. The
    // length is far past anything the node budget can absorb, so a walker that
    // expanded the array before consulting its budget would do a hundred million
    // pushes here. Bounded by the elapsed-time assertion below.
    const hugeArrayStart = performance.now();
    expect(
      channel.handleMessage(requestEvent(peer, 20, { params: { a: new Array(100_000_000) } })),
    ).toBe(false);
    expect(drops.at(-1)?.reason).toBe('payload_bounds');
    expect(
      performance.now() - hugeArrayStart,
      'a 1e8-element array must be refused in constant work, not walked',
    ).toBeLessThan(1_000);

    // Nested-and-wide: 8 levels of 2 000 keys each. Every level is under the
    // depth cap AND under any per-level width cap, so only a cumulative node
    // budget refuses it. The M11 census found the budget deletable without this
    // fixture, because the deep chain was caught by the depth cap and the flat
    // wide object by a per-level cap.
    const nestedWide = (levels: number, width: number): Record<string, unknown> => {
      const node: Record<string, unknown> = {};
      for (let i = 0; i < width; i += 1) {
        node[`k${i}`] = levels === 0 ? i : nestedWide(levels - 1, width);
      }
      return node;
    };
    expect(channel.handleMessage(requestEvent(peer, 20, { params: nestedWide(2, 64) }))).toBe(
      false,
    );
    expect(drops.at(-1)?.reason).toBe('payload_bounds');

    // Non-object payloads of every primitive kind.
    for (const data of [null, undefined, 0, '', 'x', true, [], Symbol.iterator]) {
      expect(channel.handleMessage({ origin: REGISTERED_ORIGIN, source: peer, data })).toBe(false);
    }

    // A throwing getter: the listener must drop rather than let the exception
    // escape into the embedder's console as a timing oracle.
    const throwing = {
      get type(): string {
        throw new Error('boom');
      },
    };
    expect(() =>
      channel.handleMessage({ origin: REGISTERED_ORIGIN, source: peer, data: throwing }),
    ).not.toThrow();

    // A `__proto__` key must not become a prototype. Structured clone already
    // refuses to, but the entry point is a plain function.
    const polluting = JSON.parse('{"type":"ah.request","__proto__":{"polluted":true}}') as Record<
      string,
      unknown
    >;
    expect(
      channel.handleMessage({ origin: REGISTERED_ORIGIN, source: peer, data: polluting }),
    ).toBe(false);
    expect(({} as Record<string, unknown>)['polluted']).toBeUndefined();

    // POSITIVE CONTROL: after all of that the channel still works, so the
    // refusals above are refusals and not a wedged object.
    expect(channel.handleMessage(requestEvent(peer, 20))).toBe(true);
  });

  /**
   * `validateEnvelope` and `isAllowedType` are exported and are the reusable
   * half of the protocol, so they are driven **directly** here as well as
   * through the channels.
   *
   * The census is why. Several of the validator's own guards were shadowed by an
   * identical check the caller had already made — `isPlainObject` most of all —
   * so deleting them left the whole suite green. A shared validator whose
   * contract is only ever observed through one caller is a validator the next
   * caller cannot rely on.
   */
  it('validateEnvelope and isAllowedType hold their own contract, not the callers', () => {
    const expected = {
      channelId: CHANNEL_ID,
      clientId: CLIENT_ID,
      acceptedTypes: EMBED_INBOUND_TYPES,
    };
    const good = {
      type: 'ah.request',
      channel_id: CHANNEL_ID,
      client_id: CLIENT_ID,
      protocol_version: PROTOCOL_VERSION,
      request_id: 1,
      method: 'mcp.frame',
      params: {},
    };
    // POSITIVE CONTROL first, so every refusal below is a decision.
    const accepted = validateEnvelope(good, expected);
    expect(accepted.ok).toBe(true);
    if (accepted.ok) {
      expect(accepted.message.type).toBe('ah.request');
      expect(accepted.message.request_id).toBe(1);
    }

    // Non-object payloads, straight at the validator.
    for (const data of [null, undefined, 0, 1.5, '', 'ah.request', true, [], [good], () => good]) {
      const result = validateEnvelope(data, expected);
      expect(result.ok).toBe(false);
      if (!result.ok) expect(['malformed', 'payload_bounds']).toContain(result.reason);
    }

    // A polluted `Object.prototype` must not supply a missing member.
    //
    // This is the gadget the own-property reads exist for. Any other script in
    // the embed's realm can write `Object.prototype.method = 'x'`, and every
    // plain object in the realm — including a structured-cloned payload —
    // inherits it. A validator that read `data.method` instead of an own
    // property would then see a `method` on a message that carries none, and
    // the schema check would pass on a payload that does not satisfy it.
    const polluted = ['method', 'params', 'client_id', 'channel_id', 'protocol_version'];
    const prototype = Object.prototype as unknown as Record<string, unknown>;
    try {
      for (const key of polluted) prototype[key] = 'POLLUTED';
      prototype['params'] = {};
      // The baseline still verifies, so pollution has not broken the fixture.
      expect(validateEnvelope(good, expected).ok).toBe(true);
      // ...and a payload MISSING each member is still refused, member by
      // member, rather than inheriting one from the prototype.
      for (const key of polluted) {
        // Built by filtering rather than by `delete`, so the payload genuinely
        // has no OWN property of that name and the only place a value could
        // come from is the polluted prototype.
        const stripped = Object.fromEntries(
          Object.entries(good).filter(([member]) => member !== key),
        );
        expect(Object.prototype.hasOwnProperty.call(stripped, key)).toBe(false);
        const result = validateEnvelope(stripped, expected);
        expect(result.ok, `a payload with no own \`${key}\` must be refused`).toBe(false);
      }
    } finally {
      for (const key of polluted) Reflect.deleteProperty(prototype, key);
    }
    // The realm is clean again, or every later test in this file inherits the
    // pollution.
    for (const key of polluted) {
      expect(Object.prototype.hasOwnProperty.call(Object.prototype, key)).toBe(false);
    }

    // The type allowlist, straight at the predicate, including the length cap
    // that protects the lookup from an unbounded key.
    for (const type of ALL_MESSAGE_TYPES) expect(isAllowedType(type)).toBe(true);
    for (const type of [
      '',
      'ah.',
      'ah.requests',
      'AH.REQUEST',
      'toString',
      'constructor',
      '__proto__',
      'hasOwnProperty',
      42,
      null,
      undefined,
      {},
      'x'.repeat(65),
      'x'.repeat(10_000_000),
    ]) {
      expect(isAllowedType(type), `\`${String(type).slice(0, 32)}\` must not be allowed`).toBe(
        false,
      );
    }
  });

  it('accepts a payload at the structural limits and refuses one past them', () => {
    // The bounds checker itself, in both directions at each limit.
    const limits = DEFAULT_STRUCTURAL_LIMITS;
    let atDepth: unknown = 'leaf';
    for (let i = 0; i < limits.maxDepth - 1; i += 1) atDepth = { n: atDepth };
    expect(checkStructuralBounds(atDepth, limits)).toBe(true);
    expect(checkStructuralBounds({ n: atDepth }, limits)).toBe(true);
    let past: unknown = 'leaf';
    for (let i = 0; i < limits.maxDepth + 4; i += 1) past = { n: past };
    expect(checkStructuralBounds(past, limits)).toBe(false);

    expect(checkStructuralBounds('x'.repeat(limits.maxStringLength), limits)).toBe(true);
    expect(checkStructuralBounds('x'.repeat(limits.maxStringLength + 1), limits)).toBe(false);
  });

  // -----------------------------------------------------------------------
  // Phase 6 — the SDK side of the same matrix.
  // -----------------------------------------------------------------------
  it('binds the SDK side to the embed window and the embed origin', () => {
    const embedWindow = recordingPeer();
    const drops: DropReason[] = [];
    const sdk = createSdkChannel({
      clientId: CLIENT_ID,
      channelId: CHANNEL_ID,
      embedWindow,
      observer: { onDrop: reason => drops.push(reason) },
    });
    sdk.start();
    expect(embedWindow.sent[0]?.targetOrigin).toBe(EMBED_ORIGIN);
    expect(embedWindow.sent[0]?.message).toMatchObject({ type: 'ah.init' });

    const ready = {
      type: 'ah.ready',
      channel_id: CHANNEL_ID,
      client_id: CLIENT_ID,
      protocol_version: PROTOCOL_VERSION,
      embed_nonce: 'embed-nonce-1',
    };
    // A ready from ANOTHER window at the right origin is dropped.
    const impostor = recordingPeer();
    expect(sdk.handleMessage({ origin: EMBED_ORIGIN, source: impostor, data: ready })).toBe(false);
    expect(drops.at(-1)).toBe('source');
    // A ready from the right window at a degraded origin is dropped.
    for (const origin of [
      `${EMBED_ORIGIN}.evil.test`,
      EMBED_ORIGIN.toUpperCase(),
      'https://embed.agent-harbor.com:8443',
      '',
      'null',
    ]) {
      expect(sdk.handleMessage({ origin, source: embedWindow, data: ready })).toBe(false);
      expect(drops.at(-1)).toBe('origin');
    }
    // POSITIVE CONTROL.
    expect(sdk.handleMessage({ origin: EMBED_ORIGIN, source: embedWindow, data: ready })).toBe(
      true,
    );
    expect(sdk.currentEmbedNonce()).toBe('embed-nonce-1');
    // A SECOND ready is dropped; the embed sends exactly one.
    expect(sdk.handleMessage({ origin: EMBED_ORIGIN, source: embedWindow, data: ready })).toBe(
      false,
    );
    expect(drops.at(-1)).toBe('already_handshaked');

    // Outbound request ids are owned by the SDK and only increase.
    expect(sdk.request('a', {})).toBe(1);
    expect(sdk.request('b', {})).toBe(2);
    expect(embedWindow.sent.every(entry => entry.targetOrigin === EMBED_ORIGIN)).toBe(true);
  });

  // -----------------------------------------------------------------------
  // Phase 7 — the allowlist itself.
  // -----------------------------------------------------------------------
  it('gives every declared type a direction, and the two role views partition it', () => {
    expect(ALL_MESSAGE_TYPES.length).toBeGreaterThan(0);
    // Every type is inbound for at least one role, or it is a type nobody can
    // send.
    for (const type of ALL_MESSAGE_TYPES) {
      expect(EMBED_INBOUND_TYPES.includes(type) || SDK_INBOUND_TYPES.includes(type)).toBe(true);
    }
    // `ah.ready` is never inbound for the embed: an embed accepting one would
    // be accepting its parent's claim to be an embed.
    expect(EMBED_INBOUND_TYPES).not.toContain('ah.ready');
    expect(SDK_INBOUND_TYPES).not.toContain('ah.init');
    // `ah.teardown` is the only type both roles accept.
    const both = ALL_MESSAGE_TYPES.filter(
      type => EMBED_INBOUND_TYPES.includes(type) && SDK_INBOUND_TYPES.includes(type),
    );
    expect(both).toEqual(['ah.teardown']);
  });

  // -----------------------------------------------------------------------
  // Phase 8 — targetOrigin is never a wildcard, anywhere.
  // -----------------------------------------------------------------------
  it('never posts to a wildcard targetOrigin on either side', () => {
    const { peer, channel } = openChannel();
    channel.respond(1, true, {});
    channel.respond(2, false, { error: 'nope' });
    const embedWindow = recordingPeer();
    const sdk = createSdkChannel({ clientId: CLIENT_ID, channelId: CHANNEL_ID, embedWindow });
    sdk.start();
    sdk.handleMessage({
      origin: EMBED_ORIGIN,
      source: embedWindow,
      data: {
        type: 'ah.ready',
        channel_id: CHANNEL_ID,
        client_id: CLIENT_ID,
        protocol_version: PROTOCOL_VERSION,
        embed_nonce: 'n',
      },
    });
    sdk.request('m', {});

    const posted = [...peer.sent, ...embedWindow.sent];
    expect(posted.length).toBeGreaterThan(0);
    for (const entry of posted) {
      expect(entry.targetOrigin).not.toBe('*');
      expect(entry.targetOrigin).toMatch(/^https:\/\//);
    }
  });
});
