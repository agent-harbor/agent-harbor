/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * cspell:ignore CSPRNG handshaked
 *
 * The **SDK** side of the SDK <-> embed `postMessage` channel.
 *
 * TPWI M11. The SDK speaks first: it mints a one-time `channel_id` (CSPRNG),
 * injects the hidden relay iframe, and posts `ah.init` to it. It then accepts
 * exactly one `ah.ready`, from the embed origin and from the window it itself
 * created, and pins that pair.
 *
 * # The SDK's asymmetry with the embed
 *
 * The embed cannot know who is framing it; the SDK **can** know who it is
 * talking to, because it created the frame. So the SDK's origin expectation is a
 * single constant (`https://embed.agent-harbor.com`) rather than a list, and its
 * peer expectation is the `contentWindow` of the element it injected. Both are
 * checked, and the source check is the load-bearing one: a hostile script
 * sharing the page can post from the right origin only by having a window at
 * that origin, and even then it is not *this* frame.
 */

import {
  DEFAULT_STRUCTURAL_LIMITS,
  PROTOCOL_VERSION,
  SDK_INBOUND_TYPES,
  type ChannelObserver,
  type DropReason,
  type IncomingMessage,
  type MessagePeer,
  type MessageTarget,
  type StructuralLimits,
  type TeardownCause,
  type ValidatedMessage,
  isPlainObject,
  readIdentifier,
  validateEnvelope,
} from './protocol.js';

/** The AH relay embed origin. The only origin the SDK will speak to. */
export const EMBED_RELAY_ORIGIN = 'https://embed.agent-harbor.com';

/** How the SDK side of a channel is configured. */
export interface SdkChannelConfig {
  /** The registered client id. */
  clientId: string;
  /** The one-time `channel_id` this SDK minted. Must be CSPRNG-backed. */
  channelId: string;
  /** The `contentWindow` of the iframe the SDK injected. */
  embedWindow: MessagePeer;
  /**
   * The embed origin. Defaults to {@link EMBED_RELAY_ORIGIN}; overridable only
   * so a test can point at a fixture origin, never so a caller can widen it —
   * there is no wildcard and no list.
   */
  embedOrigin?: string;
  /** Local drop / lifecycle notifications. */
  observer?: ChannelObserver;
  /** Structural bounds on untrusted payloads. */
  limits?: StructuralLimits;
}

/** What the SDK channel is currently doing. */
export type SdkChannelState = 'idle' | 'awaiting_ready' | 'open' | 'closed';

/** The SDK side of one channel. */
export class SdkChannel {
  private readonly config: SdkChannelConfig;
  private readonly limits: StructuralLimits;
  private readonly embedOrigin: string;

  private state: SdkChannelState = 'idle';
  private embedNonce: string | undefined;
  private highestOutboundRequestId = 0;
  /**
   * The high-water mark for inbound `ah.response` ids.
   *
   * A response echoes the `request_id` of the request it answers, and this SDK
   * mints those, strictly increasing — so a response id that does not advance
   * is a replay of an answer already delivered.
   */
  private highestInboundResponseId = -1;
  /**
   * The high-water mark for inbound `ah.event` ids, kept **separately**.
   *
   * # Why two counters and not one (M12, M11 residual 4)
   *
   * M11 declared `ah.event` on the allowlist with no producer, so the two
   * inbound streams shared one counter and nothing ever interleaved them. They
   * cannot share one: `ah.response` ids come from *this* SDK's request counter
   * while `ah.event` ids come from the *embed's* own unsolicited stream, and
   * two independent producers writing to one monotonic space collide by
   * construction. One event at id 6 would then silently discard the response to
   * request 6 — a denial of service on the channel reached by ordinary traffic,
   * with no attacker involved.
   *
   * Splitting them keeps replay detection on both: each stream still has a
   * single producer and a strictly increasing id.
   */
  private highestInboundEventId = -1;
  private readonly accepted: ValidatedMessage[] = [];

  constructor(config: SdkChannelConfig) {
    this.config = config;
    this.limits = config.limits ?? DEFAULT_STRUCTURAL_LIMITS;
    this.embedOrigin = config.embedOrigin ?? EMBED_RELAY_ORIGIN;
  }

  /** The current state. */
  currentState(): SdkChannelState {
    return this.state;
  }

  /** The `embed_nonce` the embed replied with, once the handshake completed. */
  currentEmbedNonce(): string | undefined {
    return this.embedNonce;
  }

  /** Messages this channel accepted, in arrival order. */
  acceptedMessages(): readonly ValidatedMessage[] {
    return this.accepted;
  }

  /** Attach to a message target and return the detach function. */
  listen(target: MessageTarget): () => void {
    const listener = (event: IncomingMessage): void => {
      this.handleMessage(event);
    };
    target.addEventListener('message', listener);
    return () => {
      target.removeEventListener('message', listener);
    };
  }

  /**
   * Post `ah.init`. **The SDK speaks first.**
   *
   * `targetOrigin` is the exact embed origin, never `"*"`: posting `init` with a
   * wildcard would deliver `{channel_id, client_id}` to whatever document
   * happened to be loaded in the frame, which on a navigation race is not the
   * embed.
   */
  start(): void {
    if (this.state !== 'idle') return;
    this.state = 'awaiting_ready';
    this.config.embedWindow.postMessage(
      {
        type: 'ah.init',
        channel_id: this.config.channelId,
        client_id: this.config.clientId,
        protocol_version: PROTOCOL_VERSION,
      },
      this.embedOrigin,
    );
  }

  /**
   * Handle one inbound message. Returns `true` when it was accepted.
   *
   * Total, for the same reason {@link EmbedChannel.handleMessage} is: a `message`
   * listener that throws is both noisy and a side channel.
   */
  handleMessage(event: IncomingMessage): boolean {
    try {
      return this.handleValidated(event);
    } catch {
      this.drop('malformed', 'evaluating the payload threw');
      return false;
    }
  }

  private handleValidated(event: IncomingMessage): boolean {
    if (this.state === 'closed' || this.state === 'idle') {
      this.drop('not_handshaked', this.state);
      return false;
    }
    // Source identity first: the only window the SDK talks to is the frame it
    // injected. A same-origin script on the host page can post whatever it
    // likes, but it is not this object.
    if (event.source !== this.config.embedWindow) {
      this.drop('source', 'message from a window that is not the injected embed');
      return false;
    }
    if (event.origin !== this.embedOrigin) {
      this.drop('origin', 'message origin is not the embed origin');
      return false;
    }
    if (!isPlainObject(event.data)) {
      this.drop('malformed', 'payload is not an object');
      return false;
    }
    const result = validateEnvelope(event.data, {
      channelId: this.config.channelId,
      clientId: this.config.clientId,
      acceptedTypes: SDK_INBOUND_TYPES,
      limits: this.limits,
    });
    if (!result.ok) {
      this.drop(result.reason, result.detail);
      return false;
    }
    const message = result.message;

    if (message.type === 'ah.ready') {
      if (this.state !== 'awaiting_ready') {
        // A second `ready`, or one after teardown. The embed sends exactly one.
        this.drop('already_handshaked');
        return false;
      }
      const nonce = readIdentifier(message.body, 'embed_nonce');
      if (nonce === undefined) {
        this.drop('schema', 'embed_nonce');
        return false;
      }
      this.embedNonce = nonce;
      this.state = 'open';
      this.accepted.push(message);
      this.config.observer?.onHandshake?.(event.origin);
      return true;
    }

    if (this.state !== 'open') {
      this.drop('not_handshaked', message.type);
      return false;
    }
    if (message.type === 'ah.teardown') {
      this.accepted.push(message);
      this.teardown('peer_teardown');
      return true;
    }
    const requestId = message.request_id;
    const isEvent = message.type === 'ah.event';
    const highWater = isEvent ? this.highestInboundEventId : this.highestInboundResponseId;
    if (requestId === undefined || requestId <= highWater) {
      this.drop('request_id', 'replayed or non-monotonic request_id');
      return false;
    }
    if (isEvent) {
      this.highestInboundEventId = requestId;
    } else {
      this.highestInboundResponseId = requestId;
    }
    this.accepted.push(message);
    return true;
  }

  /**
   * Post a request on an open channel and return its `request_id`.
   *
   * The counter is owned here and only increments, so the SDK cannot be talked
   * into reusing one.
   */
  request(method: string, params: Record<string, unknown>): number | undefined {
    if (this.state !== 'open') return undefined;
    this.highestOutboundRequestId += 1;
    const requestId = this.highestOutboundRequestId;
    this.config.embedWindow.postMessage(
      {
        type: 'ah.request',
        channel_id: this.config.channelId,
        client_id: this.config.clientId,
        protocol_version: PROTOCOL_VERSION,
        request_id: requestId,
        method,
        params,
      },
      this.embedOrigin,
    );
    return requestId;
  }

  /** End the channel. A new one means a new `channel_id`, and a new object. */
  teardown(cause: TeardownCause): void {
    if (this.state === 'closed') return;
    this.state = 'closed';
    this.config.observer?.onTeardown?.(cause);
  }

  private drop(reason: DropReason, detail?: string): void {
    this.config.observer?.onDrop?.(reason, detail);
  }
}

/** Construct an SDK-side channel. */
export function createSdkChannel(config: SdkChannelConfig): SdkChannel {
  return new SdkChannel(config);
}
