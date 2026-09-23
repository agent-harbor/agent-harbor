/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `t_embed_origin_list_is_embed_only_and_fail_closed` — the **browser half**.
 *
 * TPWI M12, discharging M11 residual 1. The residual names three properties;
 * one of them is about an HTTP endpoint and two are about this package:
 *
 * 1. *a third-party origin cannot fetch the list (no third-party CORS)* — the
 *    server half, asserted in
 *    `platform/crates/ah-platform-api/tests/tpwi_m12_relay_handshake.rs`, which
 *    is where the CORS decision lives. Nothing here can check it: a browser
 *    test cannot observe a header a browser refuses to hand the script.
 * 2. *an embed with no list refuses every `init`, **including one from a
 *    genuinely registered origin*** — here.
 * 3. *a list fetched under a stale `origin_policy_version` is refused rather
 *    than used* — here.
 *
 * Property 2's parenthetical is the whole test. An embed with no list that
 * refuses an *unregistered* origin proves nothing: it would refuse that origin
 * with a list too. The case that distinguishes "fail closed" from "fail closed
 * by coincidence" is the origin that **would** have been admitted.
 */

import { describe, expect, it } from 'vitest';

import {
  EMBED_ORIGIN_LIST_ROUTE_TEMPLATE,
  EmbedOriginPolicyStore,
  MAX_VERIFIED_ORIGINS,
  PROTOCOL_VERSION,
  createEmbedChannel,
  embedOriginListPath,
  type DropReason,
  type EmbedOriginPolicy,
  type IncomingMessage,
  type MessagePeer,
} from '../src/index.js';

const CLIENT_ID = 'acme-docs';
const REGISTERED_ORIGIN = 'https://app.example.com';
const OTHER_ORIGIN = 'https://evil.test';

function recordingPeer(): MessagePeer & { sent: unknown[] } {
  const sent: unknown[] = [];
  return {
    sent,
    postMessage(message: unknown) {
      sent.push(message);
    },
  };
}

function channelWith(originPolicy: EmbedOriginPolicy | undefined) {
  const drops: Array<{ reason: DropReason; detail: string | undefined }> = [];
  const channel = createEmbedChannel({
    clientId: CLIENT_ID,
    originPolicy,
    mintEmbedNonce: () => 'embed-nonce-1',
    observer: { onDrop: (reason, detail) => drops.push({ reason, detail }) },
  });
  return { channel, drops };
}

function initFrom(peer: MessagePeer, origin: string): IncomingMessage {
  return {
    origin,
    source: peer,
    data: {
      type: 'ah.init',
      channel_id: 'channel-1',
      client_id: CLIENT_ID,
      protocol_version: PROTOCOL_VERSION,
    },
  };
}

/** A well-formed list response, as the endpoint serves it. */
function listResponse(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    client_id: CLIENT_ID,
    verified_origins: [REGISTERED_ORIGIN],
    origin_policy_version: 7,
    ...overrides,
  };
}

describe('t_embed_origin_list_is_embed_only_and_fail_closed', () => {
  it('the route is the one the platform serves, and is built from the template', () => {
    expect(EMBED_ORIGIN_LIST_ROUTE_TEMPLATE).toBe('/tp/{client_id}/embed/origins');
    expect(embedOriginListPath(CLIENT_ID)).toBe('/tp/acme-docs/embed/origins');
    // No query string: the list is fetched from the embed origin with no
    // parameter, so there is nowhere for a credential to be added later.
    expect(embedOriginListPath(CLIENT_ID)).not.toContain('?');
  });

  it('an embed with NO list refuses every init, including a registered origin', () => {
    const peer = recordingPeer();

    // The case that matters: a genuinely registered origin, refused.
    const withoutList = channelWith(undefined);
    expect(withoutList.channel.handleMessage(initFrom(peer, REGISTERED_ORIGIN))).toBe(false);
    expect(withoutList.channel.currentState()).toBe('awaiting_init');
    expect(withoutList.drops.map(drop => drop.reason)).toEqual(['origin_policy']);
    expect(peer.sent).toEqual([]);

    // ...and an unregistered one, obviously.
    expect(withoutList.channel.handleMessage(initFrom(peer, OTHER_ORIGIN))).toBe(false);
    expect(withoutList.drops.map(drop => drop.reason)).toEqual(['origin_policy', 'origin_policy']);

    // POSITIVE CONTROL. The SAME origin, the SAME message, the SAME peer, with
    // the list present: accepted. Without this the refusals above are
    // indistinguishable from a channel that refuses everything.
    const withList = channelWith({
      clientId: CLIENT_ID,
      verifiedOrigins: [REGISTERED_ORIGIN],
      originPolicyVersion: 7,
    });
    expect(withList.channel.handleMessage(initFrom(peer, REGISTERED_ORIGIN))).toBe(true);
    expect(withList.channel.currentState()).toBe('open');
    expect(withList.drops).toEqual([]);

    // ...and with the list present, an unregistered origin is refused for the
    // OTHER reason, which is what makes the two drop reasons load-bearing
    // rather than cosmetic.
    const alsoWithList = channelWith({
      clientId: CLIENT_ID,
      verifiedOrigins: [REGISTERED_ORIGIN],
      originPolicyVersion: 7,
    });
    expect(alsoWithList.channel.handleMessage(initFrom(peer, OTHER_ORIGIN))).toBe(false);
    expect(alsoWithList.drops.map(drop => drop.reason)).toEqual(['origin']);
  });

  it('a FAILED fetch is `unavailable`, distinguishably from a malformed response', () => {
    // Found by the TypeScript census (J01): deleting the `undefined`/`null`
    // early return left the sweep below green, because `accept` still refused —
    // as `malformed`, via `isPlainObject`. Asserting only `ok === false` cannot
    // tell the two apart, and they are different operational problems: a failed
    // fetch is an outage, a malformed body is a server that sent garbage. The
    // fix is the assertion, not the code.
    const store = new EmbedOriginPolicyStore(CLIENT_ID);
    for (const absent of [undefined, null]) {
      expect(store.accept(absent)).toEqual({ ok: false, reason: 'unavailable' });
    }
    // One variable: a response that IS present but is not an object is
    // `malformed`, so `unavailable` is about absence rather than about being
    // the refusal everything gets.
    expect(store.accept('not-an-object')).toEqual({ ok: false, reason: 'malformed' });
    expect(store.accept(listResponse({ client_id: 42 }))).toEqual({
      ok: false,
      reason: 'malformed',
    });
    // Control: the honest response is accepted.
    expect(store.accept(listResponse()).ok).toBe(true);
  });

  it('an EMPTY list is not a list: it is refused at acceptance, not silently kept', () => {
    const store = new EmbedOriginPolicyStore(CLIENT_ID);
    expect(store.accept(listResponse({ verified_origins: [] }))).toEqual({
      ok: false,
      reason: 'empty',
    });
    expect(store.current()).toBeUndefined();

    // Control: a one-element list is accepted, so "empty" is about emptiness.
    expect(store.accept(listResponse()).ok).toBe(true);
    expect(store.current()?.verifiedOrigins).toEqual([REGISTERED_ORIGIN]);
  });

  it('a list under a STALE origin_policy_version is refused rather than used', () => {
    const store = new EmbedOriginPolicyStore(CLIENT_ID);
    expect(store.accept(listResponse({ origin_policy_version: 7 })).ok).toBe(true);
    expect(store.highestSeenVersion()).toBe(7);

    // A replayed older list — from a cache that ignored `no-store`, or from an
    // attacker who kept a copy — carrying an origin that has since been
    // REMOVED. Refused, and the held list is untouched.
    const stale = store.accept(
      listResponse({
        origin_policy_version: 6,
        verified_origins: [REGISTERED_ORIGIN, 'https://removed.example.com'],
      }),
    );
    expect(stale).toEqual({ ok: false, reason: 'stale_policy_version' });
    expect(store.current()?.verifiedOrigins).toEqual([REGISTERED_ORIGIN]);
    expect(store.current()?.originPolicyVersion).toBe(7);

    // POSITIVE CONTROL, one variable changed: the SAME response at the current
    // version is accepted. The refusal is therefore about the version and not
    // about the extra origin.
    const fresh = store.accept(
      listResponse({
        origin_policy_version: 7,
        verified_origins: [REGISTERED_ORIGIN, 'https://removed.example.com'],
      }),
    );
    expect(fresh.ok).toBe(true);
    expect(store.current()?.verifiedOrigins).toHaveLength(2);
  });

  it('learning that the version has moved INVALIDATES the held list', () => {
    const store = new EmbedOriginPolicyStore(CLIENT_ID);
    expect(store.accept(listResponse({ origin_policy_version: 7 })).ok).toBe(true);

    // The same version, or an older one, changes nothing.
    store.observeCurrentVersion(7);
    expect(store.current()).toBeDefined();
    store.observeCurrentVersion(3);
    expect(store.current()).toBeDefined();

    // A bump discards it: the origin set has moved and the copy in hand may
    // admit an origin the platform has just stopped trusting.
    store.observeCurrentVersion(8);
    expect(store.current()).toBeUndefined();
    expect(store.highestSeenVersion()).toBe(8);

    // ...and the old list can no longer be re-accepted.
    expect(store.accept(listResponse({ origin_policy_version: 7 }))).toEqual({
      ok: false,
      reason: 'stale_policy_version',
    });
    // Control: the list at the new version is accepted.
    expect(store.accept(listResponse({ origin_policy_version: 8 })).ok).toBe(true);
  });

  it('a channel whose policy version is superseded stops admitting and tears down', () => {
    const peer = recordingPeer();
    const { channel, drops } = channelWith({
      clientId: CLIENT_ID,
      verifiedOrigins: [REGISTERED_ORIGIN],
      originPolicyVersion: 7,
    });
    expect(channel.handleMessage(initFrom(peer, REGISTERED_ORIGIN))).toBe(true);

    // A bump the platform reported. The open channel is torn down, because the
    // peer it pinned may be exactly the origin that was removed.
    channel.notePolicyVersion(8);
    expect(channel.currentOriginPolicy()).toBeUndefined();
    expect(channel.currentState()).toBe('closed');

    // A NEW channel built from the stale policy admits nothing either — the
    // refusal is about the absence of a current list, not about the old channel
    // object.
    const next = channelWith(undefined);
    expect(next.channel.handleMessage(initFrom(recordingPeer(), REGISTERED_ORIGIN))).toBe(false);
    expect(next.drops.map(drop => drop.reason)).toEqual(['origin_policy']);
    expect(drops.map(drop => drop.reason)).toEqual([]);
  });

  it('a list for ANOTHER client is refused, exactly', () => {
    const store = new EmbedOriginPolicyStore(CLIENT_ID);
    for (const clientId of [
      'acme-doc',
      'acme-docs-staging',
      'ACME-DOCS',
      'acme',
      ' acme-docs',
      'acme-docs ',
    ]) {
      expect(store.accept(listResponse({ client_id: clientId })), clientId).toEqual({
        ok: false,
        reason: 'wrong_client',
      });
    }
    // Control: the exact id is accepted.
    expect(store.accept(listResponse()).ok).toBe(true);

    // And a policy object for another client, handed straight to the channel,
    // is treated as no policy at all.
    const { channel, drops } = channelWith({
      clientId: 'someone-else',
      verifiedOrigins: [REGISTERED_ORIGIN],
      originPolicyVersion: 7,
    });
    expect(channel.currentOriginPolicy()).toBeUndefined();
    expect(channel.handleMessage(initFrom(recordingPeer(), REGISTERED_ORIGIN))).toBe(false);
    expect(drops.map(drop => drop.reason)).toEqual(['origin_policy']);
  });

  it('acceptance is total over hostile responses and never throws', () => {
    const store = new EmbedOriginPolicyStore(CLIENT_ID);
    const deep: Record<string, unknown> = {};
    let cursor = deep;
    for (let i = 0; i < 100_000; i += 1) {
      const next: Record<string, unknown> = {};
      cursor['next'] = next;
      cursor = next;
    }
    const cyclic: Record<string, unknown> = { client_id: CLIENT_ID };
    cyclic['self'] = cyclic;

    const hostile: unknown[] = [
      undefined,
      null,
      0,
      '',
      'a'.repeat(1_000_000),
      [],
      deep,
      cyclic,
      { client_id: CLIENT_ID, verified_origins: REGISTERED_ORIGIN, origin_policy_version: 1 },
      { client_id: CLIENT_ID, verified_origins: [1, 2, 3], origin_policy_version: 1 },
      { client_id: CLIENT_ID, verified_origins: [''], origin_policy_version: 1 },
      {
        client_id: CLIENT_ID,
        verified_origins: [REGISTERED_ORIGIN],
        origin_policy_version: -1,
      },
      {
        client_id: CLIENT_ID,
        verified_origins: [REGISTERED_ORIGIN],
        origin_policy_version: 1.5,
      },
      {
        client_id: CLIENT_ID,
        verified_origins: [REGISTERED_ORIGIN],
        origin_policy_version: Number.MAX_VALUE,
      },
      {
        client_id: CLIENT_ID,
        verified_origins: new Array(MAX_VERIFIED_ORIGINS + 1).fill(REGISTERED_ORIGIN),
        origin_policy_version: 1,
      },
      { client_id: CLIENT_ID, verified_origins: [REGISTERED_ORIGIN] },
      Object.create({ client_id: CLIENT_ID }) as unknown,
    ];
    hostile.forEach((response, index) => {
      // The message is the INDEX, not the value: serializing a 100 000-deep or
      // cyclic object to build an assertion message is itself the stack
      // overflow this case is about, and it would fire inside the *test* rather
      // than inside the subject — reporting a failure that says nothing about
      // `accept`.
      const result = store.accept(response);
      expect(result.ok, `hostile case ${index}`).toBe(false);
    });
    // Nothing hostile left a policy behind.
    expect(store.current()).toBeUndefined();
    // Control: the honest response is still accepted afterwards.
    expect(store.accept(listResponse()).ok).toBe(true);
  });
});
