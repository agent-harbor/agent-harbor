/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * cspell:ignore bfcache correlator CSPRNG handshaked
 *
 * The SDK <-> embed `postMessage` protocol: message types, the type allowlist,
 * and the schema validators both roles share.
 *
 * TPWI M11. Normative source: `platform/specs/Third-Party-Web-Integration.md`,
 * "The postMessage protocol" (lines 1693-1735).
 *
 * # Why this package is open, and why it holds BOTH roles
 *
 * The SDK half runs on a third-party site's own page; the embed half is served
 * by the commercial platform. Three options existed and only one survives
 * scrutiny:
 *
 * 1. **Schema in the SDK, embed imports it.** Open -> commercial is the safe
 *    dependency direction, but it makes the site-facing package the owner of a
 *    protocol the platform must implement, and it invites the platform to add
 *    "just one" commercial-only message type that the public schema does not
 *    describe.
 * 2. **Schema in the platform.** The SDK would then need a bare
 *    `@agent-harbor/platform/...` specifier, which
 *    `js-libs/platform-contract/src/index.ts` documents as breaking the open
 *    build outright: a runtime `.catch()` does not help, because the bundler
 *    resolves the specifier at build time while constructing the module graph.
 * 3. **This package.** A third, role-neutral, dependency-free, *public* package
 *    that both sides import. Neither party owns the schema; the open build
 *    resolves it unconditionally; and a commercial-only message type has nowhere
 *    to live that the other side would accept, because the allowlist is here.
 *
 * (3) is also the only option consistent with TPWI's own trust argument. The
 * spec's SDK section says that from the site's perspective AH-authored code runs
 * with full access to their page and that "that trust is reducible to
 * verification". A site owner auditing what their page talks to has to be able
 * to read *both* halves of the validation — a protocol whose receiving side is
 * closed source is not auditable, and the receiving side is where every drop
 * decision is made. Nothing in this package is commercially differentiating: it
 * validates messages and pins a peer. The relay socket, MCP proxying, policy
 * enforcement and account state stay in the platform.
 *
 * Phase 3 (M16-M20, open-core enforcement) audits this boundary; the reasoning
 * is recorded here rather than in a commit message so that audit has something
 * to check against.
 *
 * # Design rules this file follows
 *
 * * **No module-scope global access.** Nothing here reads `window`,
 *   `document`, `location` or `navigator`. Both roles take their environment as
 *   a parameter. That is what lets the whole protocol be driven under jsdom, and
 *   it is also what makes `t_embed_never_reads_parent_origin` checkable.
 * * **No recursion.** Every walk over untrusted data is an explicit worklist
 *   with a node budget (see {@link checkStructuralBounds}). A handler reachable
 *   by any framing site must not be able to blow the stack.
 * * **Unknown types are dropped, never rejected loudly.** Silence is the
 *   spec's disposition for an `init` from an unregistered origin, and an
 *   error reply to a message that failed validation would be an oracle.
 */

/** The protocol version this package speaks. Exact match is required. */
export const PROTOCOL_VERSION = 'ah.embed.v1';

/**
 * Every message type the protocol admits.
 *
 * The allowlist is this object's keys; nothing is accepted that is not here.
 * Each entry also records the **direction**, because a type being known is not
 * the same as a type being acceptable from the peer that sent it: an embed that
 * accepted `ah.ready` from its parent would be accepting the parent's claim to
 * be an embed.
 */
export const MESSAGE_TYPES = {
  /** SDK -> embed. Opens the handshake. The embed speaks second, never first. */
  'ah.init': 'sdk-to-embed',
  /** embed -> SDK. The only reply to a validated `ah.init`. */
  'ah.ready': 'embed-to-sdk',
  /** SDK -> embed. A request on an established channel. */
  'ah.request': 'sdk-to-embed',
  /** embed -> SDK. The reply to one `ah.request`. */
  'ah.response': 'embed-to-sdk',
  /** embed -> SDK. An unsolicited session event on an established channel. */
  'ah.event': 'embed-to-sdk',
  /** Either side. Ends the channel; no state survives it. */
  'ah.teardown': 'both',
} as const;

/** A message type, narrowed to the allowlist. */
export type MessageType = keyof typeof MESSAGE_TYPES;

/** Which peer may originate a message type. */
export type MessageDirection = (typeof MESSAGE_TYPES)[MessageType];

/** Every allowed type, as an array, for sweeps. */
export const ALL_MESSAGE_TYPES = Object.keys(MESSAGE_TYPES) as MessageType[];

/** The types an embed accepts from its peer. */
export const EMBED_INBOUND_TYPES: readonly MessageType[] = ALL_MESSAGE_TYPES.filter(
  type => MESSAGE_TYPES[type] === 'sdk-to-embed' || MESSAGE_TYPES[type] === 'both',
);

/** The types an SDK accepts from its peer. */
export const SDK_INBOUND_TYPES: readonly MessageType[] = ALL_MESSAGE_TYPES.filter(
  type => MESSAGE_TYPES[type] === 'embed-to-sdk' || MESSAGE_TYPES[type] === 'both',
);

/**
 * Every reason a message is dropped.
 *
 * Enumerated so a drop is countable and testable. None of these is ever sent
 * back to the peer: a drop is silent on the wire (see the file header) and
 * observable only through the local {@link ChannelObserver}.
 */
export type DropReason =
  /** `event.data` was not a plain object, or a property getter threw. */
  | 'malformed'
  /** `type` was absent, not a string, over-long, or outside the allowlist. */
  | 'unknown_type'
  /** A known type, from the wrong direction. */
  | 'wrong_direction'
  /** `event.origin` is not (or is no longer) the pinned peer's origin. */
  | 'origin'
  /** `event.source` is not the pinned peer object. */
  | 'source'
  /** `channel_id` is absent or is not this channel's. */
  | 'channel'
  /** `client_id` is absent or is not the one this document was served for. */
  | 'client'
  /** The per-type schema check failed. */
  | 'schema'
  /** `request_id` is absent, not a safe non-negative integer, or replayed. */
  | 'request_id'
  /** A message arrived before the handshake completed. */
  | 'not_handshaked'
  /** A second `ah.init` arrived on an already-pinned channel. */
  | 'already_handshaked'
  /** The payload exceeded a structural bound (depth, node count, string size). */
  | 'payload_bounds'
  /** The protocol version did not match exactly. */
  | 'protocol_version'
  /**
   * The embed holds no verified-origin list, so it cannot tell a registered
   * origin from any other (TPWI M12 / M11 residual 1).
   *
   * Distinct from `origin`, and deliberately so: `origin` means "we checked and
   * this origin is not on the list", while this means "there is no list". They
   * are different operational problems — the first is a misconfigured embedder,
   * the second is a platform the embed could not reach — and collapsing them
   * would hide an outage behind a stream of ordinary rejections.
   */
  | 'origin_policy';

/**
 * A peer that can be posted to.
 *
 * The narrowest useful shape of a `WindowProxy`. Narrow on purpose: the protocol
 * needs exactly one capability from the peer, and a wider type would let a
 * future author reach for `peer.location` or `peer.parent`.
 */
export interface MessagePeer {
  postMessage(message: unknown, targetOrigin: string): void;
}

/** The parts of a `MessageEvent` the protocol reads. Nothing else is touched. */
export interface IncomingMessage {
  readonly data: unknown;
  readonly origin: string;
  readonly source: MessagePeer | null | undefined;
}

/** The parts of a `Window` the protocol needs in order to listen. */
export interface MessageTarget {
  addEventListener(type: 'message', listener: (event: IncomingMessage) => void): void;
  removeEventListener(type: 'message', listener: (event: IncomingMessage) => void): void;
}

/** Local, non-wire notification of what the channel did. */
export interface ChannelObserver {
  /** A message was dropped, and why. Never sent to the peer. */
  onDrop?: (reason: DropReason, detail?: string) => void;
  /** The handshake completed. */
  onHandshake?: (peerOrigin: string) => void;
  /** The channel was torn down. */
  onTeardown?: (cause: TeardownCause) => void;
}

/** Why a channel ended. */
export type TeardownCause = 'peer_teardown' | 'navigation' | 'reload' | 'bfcache_restore' | 'local';

// ---------------------------------------------------------------------------
// Structural bounds
// ---------------------------------------------------------------------------

/** Limits applied to every untrusted payload before it is looked at further. */
export interface StructuralLimits {
  /** Maximum nesting depth. */
  maxDepth: number;
  /** Maximum number of values visited, which also bounds cyclic input. */
  maxNodes: number;
  /** Maximum length of any single string. */
  maxStringLength: number;
}

/**
 * The shipped limits.
 *
 * Deliberately small. The protocol's payloads are MCP frames and short control
 * messages; anything larger belongs on the relay socket, which has its own
 * budget (M12). A generous bound here would be a generous bound on work a
 * hostile embedder can make the embed do for free.
 */
export const DEFAULT_STRUCTURAL_LIMITS: StructuralLimits = {
  maxDepth: 16,
  maxNodes: 4096,
  maxStringLength: 64 * 1024,
};

/**
 * Whether `value` is within `limits`.
 *
 * Iterative by construction: an explicit stack, not a recursive call, so a
 * 100 000-deep object costs a bounded number of iterations instead of a
 * `RangeError: Maximum call stack size exceeded` inside a `message` listener.
 * The depth cap also terminates a **cyclic** object without needing a seen-set —
 * one more thing that could grow without bound.
 *
 * # The budget is enforced where work is created
 *
 * Every bound is checked inside `admit`, which is the **only** place an entry is
 * added to the worklist. That placement is the whole design, and the M11 census
 * is why: with the checks on the *pop* side instead, a single
 * `new Array(1e9)` was expanded into a billion pushes before the budget was ever
 * consulted, and the original code needed two extra caps (one on array length,
 * one on key count) to paper over it. Those caps are gone — checking at the
 * push site makes the budget the single bound and leaves no cap that only looks
 * like a control.
 *
 * It refuses rather than truncates: a payload that has to be trimmed to be safe
 * is a payload whose sender and receiver disagree about what was sent.
 */
export function checkStructuralBounds(value: unknown, limits: StructuralLimits): boolean {
  // Pairs of [value, depth]. `shift()` would be O(n); `pop()` is O(1) and the
  // traversal order does not matter for a bounds check.
  const stack: Array<[unknown, number]> = [];
  let nodes = 0;
  const admit = (item: unknown, depth: number): boolean => {
    if (depth > limits.maxDepth) return false;
    nodes += 1;
    if (nodes > limits.maxNodes) return false;
    stack.push([item, depth]);
    return true;
  };
  if (!admit(value, 0)) return false;
  while (stack.length > 0) {
    const entry = stack.pop();
    if (entry === undefined) break;
    const [current, depth] = entry;
    if (typeof current === 'string') {
      if (current.length > limits.maxStringLength) return false;
      continue;
    }
    if (current === null || typeof current !== 'object') continue;
    if (Array.isArray(current)) {
      // A sparse `new Array(1e9)` still *iterates* a billion holes — but
      // `admit` refuses on the 4097th, and the `return` leaves the loop there.
      for (const item of current) {
        if (!admit(item, depth + 1)) return false;
      }
      continue;
    }
    // Own enumerable string keys only. Symbols and inherited properties are not
    // part of the wire format, and `Object.keys` never walks the prototype.
    for (const key of Object.keys(current as Record<string, unknown>)) {
      if (key.length > limits.maxStringLength) return false;
      if (!admit((current as Record<string, unknown>)[key], depth + 1)) return false;
    }
  }
  return true;
}

// ---------------------------------------------------------------------------
// Field readers
// ---------------------------------------------------------------------------

/** Maximum length of a `type` string before the allowlist is even consulted. */
export const MAX_TYPE_LENGTH = 64;

/** Maximum length of an identifier (`channel_id`, `client_id`, `embed_nonce`). */
export const MAX_IDENTIFIER_LENGTH = 256;

/**
 * Read an own property without touching the prototype chain.
 *
 * Structured clone already strips getters and does not honour a `__proto__` key
 * as a prototype assignment, so a real `MessageEvent` cannot carry an inherited
 * or accessor property. This is nonetheless an own-property read, because the
 * protocol's entry point is a plain function that a future caller may invoke
 * with something that was not structured-cloned.
 */
function own(object: Record<string, unknown>, key: string): unknown {
  return Object.prototype.hasOwnProperty.call(object, key) ? object[key] : undefined;
}

/** A bounded, own-property string read. `undefined` when absent or unusable. */
function readString(
  object: Record<string, unknown>,
  key: string,
  maxLength: number,
): string | undefined {
  const value = own(object, key);
  if (typeof value !== 'string') return undefined;
  if (value.length === 0 || value.length > maxLength) return undefined;
  return value;
}

/**
 * Read a bounded opaque identifier (`channel_id`, `client_id`, `embed_nonce`,
 * an OAuth `state`) out of an untrusted payload.
 *
 * `undefined` when the member is absent, is not a string, is empty, or is longer
 * than {@link MAX_IDENTIFIER_LENGTH}. The length cap is applied before anything
 * compares or stores the value.
 */
export function readIdentifier(data: Record<string, unknown>, key: string): string | undefined {
  return readString(data, key, MAX_IDENTIFIER_LENGTH);
}

/** `true` when `value` is a plain, non-null, non-array object. */
export function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** Whether `type` is in the allowlist. Length-capped before the lookup. */
export function isAllowedType(type: unknown): type is MessageType {
  if (typeof type !== 'string') return false;
  if (type.length === 0 || type.length > MAX_TYPE_LENGTH) return false;
  return Object.prototype.hasOwnProperty.call(MESSAGE_TYPES, type);
}

// ---------------------------------------------------------------------------
// The envelope
// ---------------------------------------------------------------------------

/** Members every message carries. */
export interface Envelope {
  type: MessageType;
  channel_id: string;
  client_id: string;
  protocol_version: string;
}

/** A validated inbound message, with its payload left opaque. */
export interface ValidatedMessage extends Envelope {
  /** Present for every type except `ah.init`, `ah.ready` and `ah.teardown`. */
  request_id?: number;
  /** Type-specific members, structurally bounded but otherwise uninterpreted. */
  body: Record<string, unknown>;
}

/** The outcome of envelope validation. */
export type EnvelopeResult =
  | { ok: true; message: ValidatedMessage }
  | { ok: false; reason: DropReason; detail?: string };

/**
 * Validate the envelope of an inbound payload.
 *
 * Order matters and is cheapest-first: structural bounds, then shape, then the
 * type allowlist, then direction, then identity, then the per-type schema. A
 * flood of junk therefore costs a bounds walk rather than a schema
 * construction, and a caller never reaches a check that assumes an earlier one
 * passed.
 *
 * This function performs **no** origin and **no** source check. Those depend on
 * the transport event rather than on the payload, and keeping them out of here
 * is what stops a future refactor from "validating a message" while silently
 * dropping the two checks that bind it to a peer.
 */
export function validateEnvelope(
  data: unknown,
  expected: {
    channelId: string;
    clientId: string;
    acceptedTypes: readonly MessageType[];
    limits?: StructuralLimits;
  },
): EnvelopeResult {
  const limits = expected.limits ?? DEFAULT_STRUCTURAL_LIMITS;
  if (!checkStructuralBounds(data, limits)) {
    return { ok: false, reason: 'payload_bounds' };
  }
  if (!isPlainObject(data)) {
    return { ok: false, reason: 'malformed' };
  }
  const type = own(data, 'type');
  if (!isAllowedType(type)) {
    return { ok: false, reason: 'unknown_type' };
  }
  if (!expected.acceptedTypes.includes(type)) {
    return { ok: false, reason: 'wrong_direction', detail: type };
  }
  const version = readString(data, 'protocol_version', MAX_IDENTIFIER_LENGTH);
  if (version !== PROTOCOL_VERSION) {
    return { ok: false, reason: 'protocol_version' };
  }
  const channelId = readString(data, 'channel_id', MAX_IDENTIFIER_LENGTH);
  // Exact equality. Not `startsWith`, not a prefix, not case-insensitive: a
  // channel id is an opaque CSPRNG correlator and any two spellings of one are
  // two different channels.
  if (channelId === undefined || channelId !== expected.channelId) {
    return { ok: false, reason: 'channel' };
  }
  const clientId = readString(data, 'client_id', MAX_IDENTIFIER_LENGTH);
  if (clientId === undefined || clientId !== expected.clientId) {
    return { ok: false, reason: 'client' };
  }

  const message: ValidatedMessage = {
    type,
    channel_id: channelId,
    client_id: clientId,
    protocol_version: version,
    body: data,
  };

  if (typeRequiresRequestId(type)) {
    const requestId = own(data, 'request_id');
    if (typeof requestId !== 'number' || !Number.isSafeInteger(requestId) || requestId < 0) {
      return { ok: false, reason: 'request_id' };
    }
    message.request_id = requestId;
  }

  const schema = checkTypeSchema(type, data);
  if (schema !== undefined) {
    return { ok: false, reason: 'schema', detail: schema };
  }
  return { ok: true, message };
}

/** Whether a type carries a monotonic `request_id`. */
export function typeRequiresRequestId(type: MessageType): boolean {
  return type === 'ah.request' || type === 'ah.response' || type === 'ah.event';
}

/**
 * The per-type schema check. Returns the offending member name, or `undefined`
 * when the message satisfies its type.
 *
 * Written as an exhaustive `switch` with no `default`, so a type added to
 * {@link MESSAGE_TYPES} without a schema stops this file type-checking rather
 * than silently acquiring "no constraints".
 */
export function checkTypeSchema(
  type: MessageType,
  data: Record<string, unknown>,
): string | undefined {
  switch (type) {
    case 'ah.init':
      // Nothing beyond the envelope: `init` is the message whose whole content
      // is the claim `{channel_id, client_id}` the envelope already carries.
      return undefined;
    case 'ah.ready':
      return readString(data, 'embed_nonce', MAX_IDENTIFIER_LENGTH) === undefined
        ? 'embed_nonce'
        : undefined;
    case 'ah.request': {
      if (readString(data, 'method', MAX_TYPE_LENGTH) === undefined) return 'method';
      const params = own(data, 'params');
      return isPlainObject(params) ? undefined : 'params';
    }
    case 'ah.response': {
      const ok = own(data, 'ok');
      if (typeof ok !== 'boolean') return 'ok';
      if (ok) return isPlainObject(own(data, 'result')) ? undefined : 'result';
      return readString(data, 'error', MAX_IDENTIFIER_LENGTH) === undefined ? 'error' : undefined;
    }
    case 'ah.event': {
      if (readString(data, 'event', MAX_TYPE_LENGTH) === undefined) return 'event';
      return isPlainObject(own(data, 'payload')) ? undefined : 'payload';
    }
    case 'ah.teardown':
      return undefined;
  }
}
