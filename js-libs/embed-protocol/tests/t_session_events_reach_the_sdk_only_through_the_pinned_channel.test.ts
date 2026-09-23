/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `t_session_events_reach_the_sdk_only_through_the_pinned_channel`.
 *
 * TPWI M12, discharging **M11 residual 4**:
 *
 * > `ah.event` and `ah.response` are declared, schema-checked and have no
 * > producer. The embed can `respond()`, but nothing emits `ah.event`, and the
 * > SDK's inbound handling of both is tested only against messages the test
 * > constructs. … the types are on the allowlist now, so they are reachable by
 * > a hostile peer before anything legitimately sends them.
 * >
 * > **Verification test:** an event forged by the host page (right origin,
 * > right channel, wrong window) is dropped, and a genuine relay event is
 * > delivered.
 *
 * The events originate at the relay
 * (`third_party::relay::events::SessionEvent`), travel the socket to the embed,
 * and the embed forwards them with {@link EmbedChannel.emitEvent}. This file
 * drives the second half end to end: a real {@link EmbedChannel} posting into a
 * real {@link SdkChannel}, rather than a hand-built payload handed to one side.
 *
 * # The relay's event body is pinned here as an independent transcription
 *
 * {@link RELAY_EVENT_KINDS} and {@link relayEventBody} restate what the Rust
 * side emits. A test that derived them from the Rust would not be possible in a
 * standalone open checkout (M11 residual 2 records why a cross-language pin was
 * declined), and a test that derived them from *this* package would be a
 * tautology. So they are literals, and the Rust side asserts the same literals
 * from its end — a one-sided edit shows up as a failing test on the other side.
 */

import { describe, expect, it } from 'vitest';

import {
  PROTOCOL_VERSION,
  createEmbedChannel,
  createSdkChannel,
  type DropReason,
  type EmbedOriginPolicy,
  type IncomingMessage,
  type MessagePeer,
} from '../src/index.js';

const CLIENT_ID = 'acme-docs';
const CHANNEL_ID = 'channel-1';
const SITE_ORIGIN = 'https://app.example.com';
const EMBED_ORIGIN = 'https://embed.agent-harbor.com';

/**
 * The session events the relay emits, transcribed from
 * `SessionEventKind::wire_name` in
 * `platform/crates/ah-platform-api/src/third_party/relay/events.rs`.
 */
const RELAY_EVENT_KINDS = [
  'session_authenticated',
  'session_started',
  'heartbeat',
  'session_paused',
  'session_resumed',
  'session_suspended',
  'grant_revoked',
  'session_closed',
] as const;

/** The relay's `ah.event` payload shape, transcribed from the same file. */
function relayEventBody(
  event: (typeof RELAY_EVENT_KINDS)[number],
  seq: number,
): { event: string; payload: Record<string, unknown> } {
  return {
    event,
    payload: {
      session_id: 'session-1',
      seq,
      at_ms: 1_790_000_000_000 + seq,
      terminal: event === 'grant_revoked' || event === 'session_closed',
    },
  };
}

function originPolicy(): EmbedOriginPolicy {
  return { clientId: CLIENT_ID, verifiedOrigins: [SITE_ORIGIN], originPolicyVersion: 1 };
}

/** A window that records what was posted to it and where. */
function recordingWindow(): MessagePeer & { sent: Array<{ message: unknown; origin: string }> } {
  const sent: Array<{ message: unknown; origin: string }> = [];
  return {
    sent,
    postMessage(message: unknown, targetOrigin: string) {
      sent.push({ message, origin: targetOrigin });
    },
  };
}

/**
 * A live pair: an SDK channel and an embed channel, handshaked, with the
 * message each side posts routed to the other.
 */
function handshakedPair() {
  const sdkDrops: Array<{ reason: DropReason; detail: string | undefined }> = [];
  const embedWindow = recordingWindow();
  const sdkWindow = recordingWindow();

  const embed = createEmbedChannel({
    clientId: CLIENT_ID,
    originPolicy: originPolicy(),
    mintEmbedNonce: () => 'embed-nonce-1',
  });
  const sdk = createSdkChannel({
    clientId: CLIENT_ID,
    channelId: CHANNEL_ID,
    embedWindow,
    embedOrigin: EMBED_ORIGIN,
    observer: { onDrop: (reason, detail) => sdkDrops.push({ reason, detail }) },
  });

  sdk.start();
  // The embed receives `ah.init` from the SDK's window, at the site origin.
  const init = embedWindow.sent.at(-1);
  expect(init).toBeDefined();
  expect(embed.handleMessage({ origin: SITE_ORIGIN, source: sdkWindow, data: init?.message })).toBe(
    true,
  );
  // ...and the SDK receives `ah.ready` from the embed window, at the embed origin.
  const ready = sdkWindow.sent.at(-1);
  expect(ready).toBeDefined();
  expect(
    sdk.handleMessage({ origin: EMBED_ORIGIN, source: embedWindow, data: ready?.message }),
  ).toBe(true);
  expect(sdk.currentState()).toBe('open');

  /** Deliver whatever the embed posted next, from the pinned window. */
  const deliverLatest = (overrides: Partial<IncomingMessage> = {}): boolean => {
    const posted = sdkWindow.sent.at(-1);
    expect(posted).toBeDefined();
    return sdk.handleMessage({
      origin: EMBED_ORIGIN,
      source: embedWindow,
      data: posted?.message,
      ...overrides,
    });
  };

  return { sdk, embed, sdkWindow, embedWindow, sdkDrops, deliverLatest };
}

describe('t_session_events_reach_the_sdk_only_through_the_pinned_channel', () => {
  it('a genuine relay event is delivered, for every event the relay can emit', () => {
    const { sdk, embed, sdkWindow, deliverLatest } = handshakedPair();

    RELAY_EVENT_KINDS.forEach((kind, index) => {
      const body = relayEventBody(kind, index + 1);
      expect(embed.emitEvent(body.event, body.payload)).toBe(true);
      // The embed posts to the pinned peer at the EXACT site origin, never `*`.
      expect(sdkWindow.sent.at(-1)?.origin).toBe(SITE_ORIGIN);
      expect(deliverLatest()).toBe(true);
    });

    const delivered = sdk.acceptedMessages().filter(message => message.type === 'ah.event');
    expect(delivered.map(message => message.body['event'])).toEqual([...RELAY_EVENT_KINDS]);
    // The payload arrives intact — asserting the variant id alone would let the
    // members be swapped undetected.
    expect(delivered[0]?.body['payload']).toEqual(
      relayEventBody('session_authenticated', 1).payload,
    );
    expect(delivered.at(-1)?.body['payload']).toEqual(relayEventBody('session_closed', 8).payload);
    // Strictly increasing event ids, one producer.
    expect(delivered.map(message => message.request_id)).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
  });

  it('an event forged by the host page — right origin, right channel, WRONG window — is dropped', () => {
    const { sdk, embed, sdkWindow, sdkDrops, deliverLatest } = handshakedPair();
    const body = relayEventBody('grant_revoked', 1);
    expect(embed.emitEvent(body.event, body.payload)).toBe(true);
    const genuine = sdkWindow.sent.at(-1)?.message;

    // The host page replays the BYTE-IDENTICAL event from a window of its own.
    // Everything matches except the source object, which is the one fact a
    // same-origin script on the page cannot forge.
    const hostilePage = recordingWindow();
    expect(sdk.handleMessage({ origin: EMBED_ORIGIN, source: hostilePage, data: genuine })).toBe(
      false,
    );
    expect(sdkDrops.map(drop => drop.reason)).toEqual(['source']);
    expect(sdk.acceptedMessages().filter(message => message.type === 'ah.event')).toHaveLength(0);

    // POSITIVE CONTROL, one variable changed: the same bytes from the pinned
    // window are delivered. Without this the drop above is indistinguishable
    // from an SDK that drops every event.
    expect(deliverLatest()).toBe(true);
    expect(sdk.acceptedMessages().filter(message => message.type === 'ah.event')).toHaveLength(1);
  });

  it('an event from the wrong origin, or for the wrong channel or client, is dropped', () => {
    const { sdk, embed, embedWindow, sdkWindow, sdkDrops } = handshakedPair();
    const body = relayEventBody('session_started', 1);
    expect(embed.emitEvent(body.event, body.payload)).toBe(true);
    const genuine = sdkWindow.sent.at(-1)?.message as Record<string, unknown>;

    const cases: Array<[string, IncomingMessage]> = [
      ['origin', { origin: SITE_ORIGIN, source: embedWindow, data: genuine }],
      [
        'origin',
        // An extension of the embed origin, which a `startsWith` compare admits.
        { origin: `${EMBED_ORIGIN}.evil.test`, source: embedWindow, data: genuine },
      ],
      ['origin', { origin: EMBED_ORIGIN.toUpperCase(), source: embedWindow, data: genuine }],
      [
        'channel',
        {
          origin: EMBED_ORIGIN,
          source: embedWindow,
          data: { ...genuine, channel_id: 'channel-2' },
        },
      ],
      [
        'client',
        {
          origin: EMBED_ORIGIN,
          source: embedWindow,
          data: { ...genuine, client_id: 'someone-else' },
        },
      ],
      [
        'protocol_version',
        {
          origin: EMBED_ORIGIN,
          source: embedWindow,
          data: { ...genuine, protocol_version: `${PROTOCOL_VERSION}.1` },
        },
      ],
      [
        'schema',
        {
          origin: EMBED_ORIGIN,
          source: embedWindow,
          data: { ...genuine, payload: 'not-an-object' },
        },
      ],
    ];
    for (const [expected, event] of cases) {
      const before = sdkDrops.length;
      expect(sdk.handleMessage(event), expected).toBe(false);
      expect(sdkDrops.slice(before).map(drop => drop.reason)).toEqual([expected]);
    }
    expect(sdk.acceptedMessages().filter(message => message.type === 'ah.event')).toHaveLength(0);

    // POSITIVE CONTROL: unmodified, from the pinned window, at the exact embed
    // origin — delivered.
    expect(sdk.handleMessage({ origin: EMBED_ORIGIN, source: embedWindow, data: genuine })).toBe(
      true,
    );
  });

  it('a replayed event is dropped, and events do not collide with responses', () => {
    const { sdk, embed, sdkWindow, sdkDrops, deliverLatest } = handshakedPair();

    // The SDK asks a question; the embed answers it. The response echoes the
    // SDK's own request id.
    const requestId = sdk.request('tools/list', {});
    expect(requestId).toBe(1);
    expect(embed.respond(requestId ?? 0, true, { tools: [] })).toBe(true);
    expect(deliverLatest()).toBe(true);

    // The embed then emits an event. Its id comes from the embed's OWN counter
    // and starts at 1 — the same number the response just used. Under a single
    // shared inbound counter this event would be silently discarded, which is
    // the defect M11 residual 4 exposed and M12 fixed.
    const body = relayEventBody('heartbeat', 1);
    expect(embed.emitEvent(body.event, body.payload)).toBe(true);
    const genuine = sdkWindow.sent.at(-1) as { message: Record<string, unknown>; origin: string };
    expect(genuine.message['request_id']).toBe(1);
    expect(deliverLatest()).toBe(true);
    expect(sdk.acceptedMessages().filter(message => message.type === 'ah.event')).toHaveLength(1);

    // ...and the reverse: a second request/response at id 2 is still delivered
    // after the event, so the two streams do not consume each other's ids.
    const second = sdk.request('tools/call', {});
    expect(second).toBe(2);
    expect(embed.respond(second ?? 0, true, { ok: true })).toBe(true);
    expect(deliverLatest()).toBe(true);
    expect(sdk.acceptedMessages().filter(message => message.type === 'ah.response')).toHaveLength(
      2,
    );

    // A REPLAY of the event is still refused: each stream keeps its own
    // strictly-increasing id.
    const before = sdkDrops.length;
    expect(
      sdk.handleMessage({
        origin: EMBED_ORIGIN,
        source: (sdk as unknown as { config: { embedWindow: MessagePeer } }).config.embedWindow,
        data: genuine.message,
      }),
    ).toBe(false);
    expect(sdkDrops.slice(before).map(drop => drop.reason)).toEqual(['request_id']);
  });

  it('no event is accepted before the handshake or after the teardown', () => {
    const { sdk, embed, embedWindow, sdkWindow, sdkDrops } = handshakedPair();
    const body = relayEventBody('session_started', 1);
    expect(embed.emitEvent(body.event, body.payload)).toBe(true);
    const genuine = sdkWindow.sent.at(-1)?.message;

    sdk.teardown('local');
    const before = sdkDrops.length;
    expect(sdk.handleMessage({ origin: EMBED_ORIGIN, source: embedWindow, data: genuine })).toBe(
      false,
    );
    expect(sdkDrops.slice(before).map(drop => drop.reason)).toEqual(['not_handshaked']);

    // ...and the embed will not emit on a closed channel either.
    embed.teardown('local');
    expect(embed.emitEvent('heartbeat', {})).toBe(false);
  });
});
