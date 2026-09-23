/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * cspell:ignore bfcache canonicalisation CSPRNG handshaked postable spoofable
 *
 * The **embed** side of the SDK <-> embed `postMessage` channel: the inverted
 * handshake, peer pinning, and the drop rules for everything after it.
 *
 * TPWI M11. Normative source: `platform/specs/Third-Party-Web-Integration.md`
 * lines 1693-1735.
 *
 * # What this file must never do, and how that is enforced
 *
 * A cross-origin child **cannot** read `window.parent.origin` or
 * `window.parent.location` — any such access throws a `SecurityError` — and
 * `document.referrer` is not a security signal (it is suppressed and spoofable
 * through `Referrer-Policy`). Which sites may frame a given client's embed is
 * enforced **only** by the server-set
 * `Content-Security-Policy: frame-ancestors <that client's verified origins>`
 * header, which the browser applies *before* this document loads
 * (spec lines 1699-1707).
 *
 * So this file reads no parent property, no `top`, no `referrer` and no
 * `location.ancestorOrigins`. That is not a style preference: a check built on
 * any of them would be a **confused deputy** — it would look like validation, it
 * would pass for the attacker in the cases that matter, and its presence would
 * make a reviewer believe the embed was defending itself when the server already
 * had to.
 *
 * Two tests hold it: `t_embed_never_reads_parent_origin` scans this source for
 * the forbidden accesses (with a positive control, so the scanner is not
 * vacuous) and separately drives a complete handshake against a hostile `window`
 * whose `parent`, `top` and `document.referrer` **throw on access**. If any code
 * path here touched one, the runtime half would fail.
 *
 * `event.origin` and `event.source`, by contrast, are read constantly — they are
 * properties of a *message*, supplied by the user agent, and they are the only
 * peer facts a cross-origin child legitimately has.
 */

import {
  DEFAULT_STRUCTURAL_LIMITS,
  EMBED_INBOUND_TYPES,
  PROTOCOL_VERSION,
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
import type { EmbedOriginPolicy } from './origin-policy.js';

/** The one pending Transport-B auth flow an iframe reload may restore. */
export interface PendingAuthFlow {
  /**
   * The OAuth `state` / `embed_nonce` the return URL carried.
   *
   * The flow is keyed by this, and restored **only** on an exact match, "never
   * blindly, so concurrent tabs don't clobber each other" (spec line 1731).
   */
  state: string;
  /** The channel id the flow was started on. */
  channelId: string;
  /** The `embed_nonce` the flow was started with. */
  embedNonce: string;
}

/** How the embed side of a channel is configured. */
export interface EmbedChannelConfig {
  /**
   * The client id **this document was served for**, taken from the served-for
   * identity of the relay document and never from a message.
   */
  clientId: string;
  /**
   * The client's verified-origin list, as fetched from the embed-origin-only
   * endpoint, or **`undefined` when the embed could not obtain one**.
   *
   * `undefined` is not an omission to be tolerated: a channel constructed
   * without a policy refuses **every** `init`, including one from a genuinely
   * registered origin, because with no list it cannot tell the two apart. See
   * `origin-policy.ts` for the whole argument and
   * `t_embed_origin_list_is_embed_only_and_fail_closed` for the assertion.
   *
   * TPWI M12 discharges M11 residual 1 here. M11 injected a bare
   * `readonly string[]` and did not say where it came from; a bare array's
   * absent case is an *empty* array, which admits nothing only by accident, and
   * an accidental safety property is one an optimisation removes.
   */
  originPolicy: EmbedOriginPolicy | undefined;
  /** Draws a fresh `embed_nonce`. Must be CSPRNG-backed in production. */
  mintEmbedNonce: () => string;
  /** Local drop / lifecycle notifications. Never sent to the peer. */
  observer?: ChannelObserver;
  /** Structural bounds on untrusted payloads. */
  limits?: StructuralLimits;
  /**
   * **The single documented exception to the teardown rule** (spec lines
   * 1726-1734): the `state` the return URL carried, and the persisted flow
   * looked up by it. Absent for an ordinary load, an ordinary reload, and a
   * bfcache restore — all of which get a new channel and reuse nothing.
   */
  pendingAuthResumption?: {
    returnedState: string | undefined;
    flow: PendingAuthFlow | undefined;
  };
}

/** What the channel is currently doing. */
export type EmbedChannelState =
  /** No peer pinned. The only message accepted is `ah.init`. */
  | 'awaiting_init'
  /** A peer is pinned and `ready` has been sent. */
  | 'open'
  /** Ended. Nothing is accepted; re-handshaking means a new channel object. */
  | 'closed';

/** A message the embed accepted, with its peer. */
export interface AcceptedMessage {
  message: ValidatedMessage;
  peerOrigin: string;
}

/**
 * The embed side of one channel.
 *
 * One instance is one `channel_id`, and there is no `reset()`. A teardown closes
 * the object for good; re-handshaking means constructing a new channel with a
 * new id. "No state survives implicitly" (spec line 1726) is therefore a property
 * of the object graph rather than of a method somebody has to remember to call.
 */
export class EmbedChannel {
  private readonly config: EmbedChannelConfig;
  private readonly limits: StructuralLimits;
  /**
   * The verified-origin list, or `undefined`.
   *
   * Not flattened into a `readonly string[]` on purpose: the absent case must
   * stay distinguishable from the empty case all the way to the check, or
   * "refuse when the list is absent" degrades into "refuse when the list admits
   * nothing", which is the same behaviour for the wrong reason and stops being
   * true the moment somebody supplies a default.
   */
  private originPolicy: EmbedOriginPolicy | undefined;

  private state: EmbedChannelState = 'awaiting_init';
  private peer: MessagePeer | undefined;
  private peerOrigin: string | undefined;
  private channelId: string | undefined;
  private embedNonce: string | undefined;
  private highestRequestId = -1;
  /**
   * The embed's own outbound `ah.event` counter (M12 / M11 residual 4).
   *
   * Separate from the ids `respond` echoes, because those belong to the SDK's
   * request space and this one is the embed's own unsolicited stream.
   */
  private highestOutboundEventId = 0;
  private resumedFlow: PendingAuthFlow | undefined;
  private readonly accepted: AcceptedMessage[] = [];

  constructor(config: EmbedChannelConfig) {
    this.config = config;
    this.limits = config.limits ?? DEFAULT_STRUCTURAL_LIMITS;
    // A policy for a DIFFERENT client is treated as no policy at all. The store
    // already refuses one at `accept` time, but a channel can be constructed
    // with a policy object directly, and the document's own `client_id` is the
    // authority either way.
    this.originPolicy =
      config.originPolicy !== undefined && config.originPolicy.clientId === config.clientId
        ? config.originPolicy
        : undefined;

    const resumption = config.pendingAuthResumption;
    if (
      resumption !== undefined &&
      typeof resumption.returnedState === 'string' &&
      resumption.returnedState.length > 0 &&
      resumption.flow !== undefined &&
      // EXACT match on the flow key. An ordinary reload with no matching
      // pending-flow `state` "still gets a new channel and reuses nothing"
      // (spec line 1733).
      resumption.flow.state === resumption.returnedState
    ) {
      this.resumedFlow = resumption.flow;
      this.channelId = resumption.flow.channelId;
      this.embedNonce = resumption.flow.embedNonce;
    }
  }

  /** The current state. */
  currentState(): EmbedChannelState {
    return this.state;
  }

  /** The pinned channel id, once one exists. */
  currentChannelId(): string | undefined {
    return this.channelId;
  }

  /** The `embed_nonce` this channel replied with. */
  currentEmbedNonce(): string | undefined {
    return this.embedNonce;
  }

  /** The pinned peer's origin, once the handshake has completed. */
  currentPeerOrigin(): string | undefined {
    return this.peerOrigin;
  }

  /** Messages this channel accepted, in arrival order. */
  acceptedMessages(): readonly AcceptedMessage[] {
    return this.accepted;
  }

  /** Whether this channel was restored from a pending Transport-B auth flow. */
  isResumedPendingAuth(): boolean {
    return this.resumedFlow !== undefined;
  }

  /**
   * The verified-origin list this channel is pinning against, if it has one.
   *
   * Exposed so a test — and an operator dashboard — can tell "no list" from "a
   * list that admits nothing", which is the distinction the whole fail-closed
   * rule turns on.
   */
  currentOriginPolicy(): EmbedOriginPolicy | undefined {
    return this.originPolicy;
  }

  /**
   * Record that the platform reports `version` as the current
   * `origin_policy_version`.
   *
   * A version **above** the one this channel's list was fetched under discards
   * the list: the client's origin set has moved, and the copy in hand describes
   * a policy that no longer applies — which, if the bump was a *removal*, means
   * it admits an origin the platform has just stopped trusting. From that point
   * every `init` is refused until a fresh list is supplied, and an **open**
   * channel is torn down, because the peer it pinned may be exactly the origin
   * that was removed.
   *
   * TPWI M12 / M11 residual 1: *"a list fetched under a stale
   * `origin_policy_version` is refused rather than used."*
   */
  notePolicyVersion(version: number): void {
    if (!Number.isSafeInteger(version) || version < 0) return;
    const policy = this.originPolicy;
    if (policy === undefined || policy.originPolicyVersion >= version) return;
    this.originPolicy = undefined;
    if (this.state === 'open') {
      this.teardown('local');
    }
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
   * Handle one inbound message. The protocol's whole entry point.
   *
   * Returns `true` when the message was accepted. A `false` is always a silent
   * drop: nothing is posted back, because a reply distinguishable from silence
   * would tell an unregistered origin which of its guesses was closest.
   *
   * **Total.** No input makes this throw. That is not defensive decoration: an
   * exception escaping a `message` listener surfaces in the embedder's console
   * and, worse, is a side channel about *which* check failed — a hostile page
   * that can tell "threw" from "returned" can binary-search a channel id. The
   * `catch` converts every unexpected condition into the same silent drop that
   * a malformed payload gets, and an exception is possible even from plain data:
   * a payload with a throwing accessor property reaches the bounds walk before
   * any of the protocol's own checks.
   */
  handleMessage(event: IncomingMessage): boolean {
    try {
      if (this.state === 'closed') {
        this.drop('not_handshaked', 'channel is closed');
        return false;
      }
      return this.state === 'awaiting_init'
        ? this.handleInit(event)
        : this.handleOnOpenChannel(event);
    } catch {
      this.drop('malformed', 'evaluating the payload threw');
      return false;
    }
  }

  /**
   * The inverted handshake. **The SDK speaks first; the embed never emits an
   * unsolicited `ready`** (spec lines 1708-1715).
   */
  private handleInit(event: IncomingMessage): boolean {
    const origin = event.origin;
    // ---- Origin, first and exactly. ------------------------------------
    // EXACT equality against the registered set. Not `startsWith` (which would
    // admit `https://app.example.com.evil.test`), not `endsWith` (which would
    // admit `https://evil.test/https://app.example.com`), not `includes`, not
    // case-insensitive. A serialized origin's host is already lowercase by
    // RFC 6454 canonicalisation, so exactness costs nothing.
    //
    // This check is load-bearing in its own right, NOT defence in depth over
    // one the browser already made: `frame-ancestors` constrains the *ancestor
    // chain* — who may embed this document — while ANY window holding a
    // reference to this frame can `postMessage` to it: an opener, a sibling
    // frame, a popup, a `window.open`ed page that kept a handle. None of those
    // is an ancestor, so none is covered by the CSP. The two answer different
    // questions and both are required.
    //
    // Recorded in the spec as well, because the sentence "framing is enforced
    // ONLY by the server-set header" is true of framing and reads, out of
    // context, as though it were true of the channel: TPWI "The postMessage
    // protocol", item 2, "Clarification (M11)".
    //
    // **The list must exist before the list can be consulted** (M12 / M11
    // residual 1). With no list there is no origin an `init` could be on, so
    // every `init` is refused — including one from a genuinely registered
    // origin, which is the case that distinguishes "fail closed" from
    // "fail closed by coincidence". The refusal is a distinct reason so an
    // operator can tell a missing list from a wrong origin.
    const policy = this.originPolicy;
    if (policy === undefined) {
      this.drop('origin_policy', 'the embed holds no verified-origin list');
      return false;
    }
    if (typeof origin !== 'string' || !policy.verifiedOrigins.includes(origin)) {
      // "An `init` from an unregistered origin is dropped silently."
      this.drop('origin', 'init from an unregistered origin');
      return false;
    }
    // ---- A peer object must exist and be pinnable. ----------------------
    const source = event.source;
    if (source === null || source === undefined || typeof source.postMessage !== 'function') {
      this.drop('source', 'init carried no postable source');
      return false;
    }
    // ---- The payload, and the channel id it proposes. -------------------
    if (!isPlainObject(event.data)) {
      this.drop('malformed', 'init payload is not an object');
      return false;
    }
    const proposedChannelId = readIdentifier(event.data, 'channel_id');
    if (proposedChannelId === undefined) {
      this.drop('channel', 'init carried no well-formed channel_id');
      return false;
    }
    // A resumed pending-auth flow accepts **only** its own channel id. The
    // exception restores one flow, not a free choice of channel.
    if (this.channelId !== undefined && proposedChannelId !== this.channelId) {
      this.drop('channel', 'init did not carry the resumed flow channel_id');
      return false;
    }

    const result = validateEnvelope(event.data, {
      channelId: proposedChannelId,
      // `client_id` is checked against the id this DOCUMENT was served for,
      // which is server state, never a value taken from the message.
      clientId: this.config.clientId,
      acceptedTypes: EMBED_INBOUND_TYPES,
      limits: this.limits,
    });
    if (!result.ok) {
      this.drop(result.reason, result.detail);
      return false;
    }
    if (result.message.type !== 'ah.init') {
      // A `request`/`teardown` before the handshake: known type, right
      // direction, wrong moment.
      this.drop('not_handshaked', result.message.type);
      return false;
    }

    // ---- Pin, then and only then reply. ---------------------------------
    this.peer = source;
    this.peerOrigin = origin;
    this.channelId = proposedChannelId;
    this.embedNonce = this.embedNonce ?? this.config.mintEmbedNonce();
    this.state = 'open';
    this.accepted.push({ message: result.message, peerOrigin: origin });
    this.config.observer?.onHandshake?.(origin);

    this.post({
      type: 'ah.ready',
      channel_id: this.channelId,
      client_id: this.config.clientId,
      protocol_version: PROTOCOL_VERSION,
      embed_nonce: this.embedNonce,
    });
    return true;
  }

  /** Every message after the handshake. */
  private handleOnOpenChannel(event: IncomingMessage): boolean {
    // ---- Source identity, not just origin. ------------------------------
    // Object identity against the pinned `WindowProxy`. This is the check that
    // origin alone cannot make: two frames from the same registered origin are
    // two different peers, and only one of them handshaked.
    if (event.source !== this.peer) {
      this.drop('source', 'message from a window that is not the pinned peer');
      return false;
    }
    // ---- Origin, exactly, and still. ------------------------------------
    if (event.origin !== this.peerOrigin) {
      this.drop('origin', 'message origin is not the pinned peer origin');
      return false;
    }
    if (!isPlainObject(event.data)) {
      this.drop('malformed', 'payload is not an object');
      return false;
    }
    const channelId = this.channelId;
    if (channelId === undefined) {
      this.drop('not_handshaked', 'no channel is pinned');
      return false;
    }
    const result = validateEnvelope(event.data, {
      channelId,
      clientId: this.config.clientId,
      acceptedTypes: EMBED_INBOUND_TYPES,
      limits: this.limits,
    });
    if (!result.ok) {
      this.drop(result.reason, result.detail);
      return false;
    }
    const message = result.message;
    if (message.type === 'ah.init') {
      // A second `init` on a pinned channel. Dropped rather than honoured: the
      // alternative is letting whoever posts last own the channel.
      this.drop('already_handshaked');
      return false;
    }
    if (message.type === 'ah.teardown') {
      this.accepted.push({ message, peerOrigin: event.origin });
      this.teardown('peer_teardown');
      return true;
    }
    // ---- Monotonic request id. ------------------------------------------
    const requestId = message.request_id;
    if (requestId === undefined || requestId <= this.highestRequestId) {
      this.drop('request_id', 'replayed or non-monotonic request_id');
      return false;
    }
    this.highestRequestId = requestId;
    this.accepted.push({ message, peerOrigin: event.origin });
    return true;
  }

  /**
   * Send a message to the pinned peer.
   *
   * `targetOrigin` is the pinned origin, **always exactly**, never `"*"`
   * (spec line 1735). There is no parameter through which a caller could supply
   * a different one.
   */
  private post(payload: Record<string, unknown>): void {
    const peer = this.peer;
    const origin = this.peerOrigin;
    if (peer === undefined || origin === undefined) return;
    peer.postMessage(payload, origin);
  }

  /**
   * Send a response on an open channel.
   *
   * Returns `false` when the channel is not open, rather than throwing: a
   * teardown that races a reply is ordinary, not exceptional.
   */
  respond(requestId: number, ok: boolean, body: Record<string, unknown>): boolean {
    if (this.state !== 'open' || this.channelId === undefined) return false;
    this.post({
      type: 'ah.response',
      channel_id: this.channelId,
      client_id: this.config.clientId,
      protocol_version: PROTOCOL_VERSION,
      request_id: requestId,
      ok,
      ...(ok ? { result: body } : { error: String(body['error'] ?? 'error') }),
    });
    return true;
  }

  /**
   * Emit an unsolicited `ah.event` on an open channel.
   *
   * **M12 / M11 residual 4's producer.** `ah.event` has been on the allowlist
   * since M11 with nothing to send it, because the events come from the relay
   * socket and the relay socket did not exist. `event` and `payload` are the
   * two members the relay produces
   * (`third_party::relay::events::SessionEvent::ah_event_body`); the envelope is
   * this channel's, and none of it is taken from the relay.
   *
   * The `request_id` comes from a counter owned **here** and separate from the
   * one `respond` echoes — see {@link SdkChannel}'s two inbound high-water marks
   * for why one shared id space would let an event silently discard a response.
   *
   * Returns `false` when the channel is not open. An event that races a
   * teardown is ordinary, not exceptional.
   */
  emitEvent(event: string, payload: Record<string, unknown>): boolean {
    if (this.state !== 'open' || this.channelId === undefined) return false;
    this.highestOutboundEventId += 1;
    this.post({
      type: 'ah.event',
      channel_id: this.channelId,
      client_id: this.config.clientId,
      protocol_version: PROTOCOL_VERSION,
      request_id: this.highestOutboundEventId,
      event,
      payload,
    });
    return true;
  }

  /**
   * Redeem the resumed pending-auth flow and **immediately rotate**
   * (spec lines 1731-1733).
   *
   * Rotation is spelled as a teardown that retires the channel id: the flow's
   * channel cannot be handshaked again, so "rotate to a fresh `channel_id`"
   * becomes a property the object enforces rather than a step a caller performs.
   *
   * Returns `false` when there is no resumed flow — an ordinary reload has
   * nothing to redeem, and calling this on one must not quietly succeed.
   */
  redeemResumedPendingAuth(): boolean {
    if (this.resumedFlow === undefined) return false;
    this.resumedFlow = undefined;
    this.teardown('local');
    return true;
  }

  /**
   * Note a page-lifecycle transition.
   *
   * Navigation, reload and bfcache restore all tear the channel down; a new
   * `channel_id` is required afterwards, and this object cannot produce one.
   * The pending-auth exception is **not** applied here — it is a constructor-time
   * decision keyed on the return URL's `state`, precisely so that an ordinary
   * reload cannot reach it.
   */
  noteLifecycle(cause: Extract<TeardownCause, 'navigation' | 'reload' | 'bfcache_restore'>): void {
    this.teardown(cause);
  }

  /**
   * End the channel.
   *
   * There is deliberately **no** per-object "retired channel id" set.
   * An earlier draft kept one, and the M11 mutation census showed it was
   * unreachable: `teardown` sets the state to `closed`, `handleMessage` refuses
   * everything in that state, and `handleInit` — the only reader of such a set —
   * runs only while `awaiting_init`. Deleting a dead check is the correct
   * disposition, because a control nobody can reach is worse than no control: it
   * reads as enforcement and enforces nothing.
   *
   * A per-object set could not have carried the rule anyway. Re-handshaking
   * means a **new** `EmbedChannel`, which would have its own empty set, so
   * cross-load `channel_id` reuse was never something this side could refuse.
   * It is refused where the state actually lives: M6's embed-key replay key
   * `{client_id, channel_id, embed_nonce}` and M11's server-side
   * `ChannelBindingVerifier`, whose per-`{client_id, channel_id}` counter is
   * strictly increasing and never reset by eviction.
   */
  teardown(cause: TeardownCause): void {
    if (this.state === 'closed') return;
    this.state = 'closed';
    this.peer = undefined;
    this.peerOrigin = undefined;
    this.highestRequestId = -1;
    this.config.observer?.onTeardown?.(cause);
  }

  private drop(reason: DropReason, detail?: string): void {
    this.config.observer?.onDrop?.(reason, detail);
  }
}

/** Construct an embed-side channel. */
export function createEmbedChannel(config: EmbedChannelConfig): EmbedChannel {
  return new EmbedChannel(config);
}
