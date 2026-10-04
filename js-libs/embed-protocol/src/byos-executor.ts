/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * cspell:ignore byos uninspected
 *
 * The BYOS browser executor's **browser-resident** command discipline
 * (TPWI M21 deliverable 4).
 *
 * # Why this half is here and not in the platform crate
 *
 * The platform crate owns the executor's header contract, its budget ledger and
 * its release binding, and it can decide every one of those server-side. It
 * cannot decide the one thing that only exists in a browser: **where a message
 * came from**. `MessageEvent.source`, `MessageEvent.origin` and the distinction
 * between a `window.postMessage`, a `ServiceWorker` message, a
 * `BroadcastChannel` and a transferred `MessagePort` are browser facts. A Rust
 * model of them is a model; this is the code that runs.
 *
 * It lives in this package for `protocol.ts`'s reason, restated for a third
 * party that is now auditing the thing that holds their *plaintext provider
 * credential*: the receiving side is where every drop decision is made, and a
 * protocol whose receiving side is closed source is not auditable.
 *
 * # The rule, in one sentence
 *
 * The executor accepts commands **only** over the platform-authenticated
 * session channel, and `window.postMessage` is not that channel — not from the
 * host page, not from the embed frame, not from a service worker, and not over
 * a `MessagePort` somebody handed it.
 *
 * # Why this is an allowlist of ONE and not a denylist
 *
 * A denylist has to guess what a message transport looks like, and every guess
 * is evadable: `BroadcastChannel`, a transferred `MessagePort`, a `storage`
 * event between two same-origin tabs, and whatever the platform adds next are
 * each a message arriving at the page. So the executor binds exactly one port
 * at bootstrap — the one the platform handed it over the authenticated
 * channel — and `createExecutorCommandChannel` refuses anything that did not
 * arrive on that object identity. Identity, not origin: an attacker who can
 * forge an origin string cannot forge a reference to a port they were never
 * given.
 *
 * # Design rules, as `protocol.ts`
 *
 * * **No module-scope global access.** Nothing here reads `window`,
 *   `document`, `navigator` or `location` at module scope, so the module is
 *   importable in a worker and in a test.
 * * **Every refusal has a reason**, from a closed set, so a site auditing the
 *   channel reads which rule fired rather than that something was dropped.
 */

/** Why the executor refused a message. */
export type ExecutorDropReason =
  /** The message did not arrive on the bound session port. */
  | 'not_the_session_port'
  /** The message's `origin` is not the platform's. */
  | 'origin_not_the_platform'
  /** The message's `source` is not the bound peer. */
  | 'source_not_the_bound_peer'
  /** The envelope is not an object, or is missing `type`. */
  | 'malformed_envelope'
  /** The `type` is not one the executor accepts. */
  | 'type_not_allowed'
  /** A `command_id` was presented twice. */
  | 'command_replayed'
  /** The envelope's `protocol_version` is not the one this build speaks. */
  | 'protocol_version_mismatch';

/** Every drop reason, in declaration order. */
export const EXECUTOR_DROP_REASONS: readonly ExecutorDropReason[] = [
  'not_the_session_port',
  'origin_not_the_platform',
  'source_not_the_bound_peer',
  'malformed_envelope',
  'type_not_allowed',
  'command_replayed',
  'protocol_version_mismatch',
] as const;

/** The protocol version this build speaks. */
export const EXECUTOR_PROTOCOL_VERSION = 1;

/**
 * The command types the executor accepts.
 *
 * An allowlist, so a type added to the platform without being added here is
 * dropped rather than dispatched. Three, and no `*`.
 */
export const EXECUTOR_COMMAND_TYPES = [
  'ah.executor.provider_call',
  'ah.executor.stop',
  'ah.executor.heartbeat',
] as const;

/** One accepted command type. */
export type ExecutorCommandType = (typeof EXECUTOR_COMMAND_TYPES)[number];

/** Whether `type` is one the executor accepts. Exact equality, never a prefix. */
export function isExecutorCommandType(type: unknown): type is ExecutorCommandType {
  return typeof type === 'string' && EXECUTOR_COMMAND_TYPES.some(allowed => allowed === type);
}

/** A command envelope as it arrives. */
export interface ExecutorCommandEnvelope {
  /** The protocol version. */
  readonly protocol_version: number;
  /** The command type. */
  readonly type: ExecutorCommandType;
  /** A single-use id. */
  readonly command_id: string;
  /** The grant this command is for. */
  readonly grant_id: string;
  /** The grant epoch. */
  readonly epoch: number;
  /** The command's payload, uninspected here. */
  readonly payload?: unknown;
}

/** What one delivery produced. */
export type ExecutorDelivery =
  | { readonly accepted: true; readonly command: ExecutorCommandEnvelope }
  | { readonly accepted: false; readonly reason: ExecutorDropReason };

/** The minimum of a `MessageEvent` the executor reads. */
export interface ExecutorMessageEvent {
  readonly data: unknown;
  readonly origin?: string;
  readonly source?: unknown;
  /** The object the message arrived on: a `MessagePort`, a `Window`, a worker. */
  readonly currentTarget?: unknown;
}

/** How the executor channel was bootstrapped. */
export interface ExecutorSessionBinding {
  /**
   * The **object** the platform handed the executor over the authenticated
   * channel. Identity, not a string: an attacker who can forge an origin cannot
   * forge a reference to a port they were never given.
   */
  readonly sessionPort: object;
  /** The platform origin the channel was established with. */
  readonly platformOrigin: string;
  /** The peer the platform named, when the transport exposes one. */
  readonly boundPeer?: object;
  /** The grant and epoch this session is for. */
  readonly grantId: string;
  /** The grant epoch. */
  readonly epoch: number;
}

/** The executor's command channel. */
export interface ExecutorCommandChannel {
  /** Offer one message. */
  readonly deliver: (event: ExecutorMessageEvent) => ExecutorDelivery;
  /** Commands accepted so far. */
  readonly accepted: () => number;
  /** Drops so far, by reason. */
  readonly drops: () => Readonly<Record<ExecutorDropReason, number>>;
}

/**
 * Create the executor's command channel.
 *
 * # Order, and why it is this order
 *
 * 1. **The port identity.** First and cheapest, and it is the check that
 *    disposes of every `window.postMessage`, every service-worker message and
 *    every `BroadcastChannel`: none of them arrives on the bound port.
 * 2. **The origin**, exactly.
 * 3. **The source**, when the transport exposes one.
 * 4. **The envelope shape**, then the version, then the type.
 * 5. **The replay**, last, because it is the only check that mutates state —
 *    so a message refused for any earlier reason does not burn a `command_id`.
 *    A refusal that consumed the id would let a hostile page invalidate the
 *    platform's next legitimate command by guessing one.
 */
export function createExecutorCommandChannel(
  binding: ExecutorSessionBinding,
): ExecutorCommandChannel {
  const spent = new Set<string>();
  let accepted = 0;
  const drops: Record<ExecutorDropReason, number> = {
    not_the_session_port: 0,
    origin_not_the_platform: 0,
    source_not_the_bound_peer: 0,
    malformed_envelope: 0,
    type_not_allowed: 0,
    command_replayed: 0,
    protocol_version_mismatch: 0,
  };

  const drop = (reason: ExecutorDropReason): ExecutorDelivery => {
    drops[reason] += 1;
    return { accepted: false, reason };
  };

  return {
    deliver(event: ExecutorMessageEvent): ExecutorDelivery {
      // 1. Object identity. `!==` on the reference.
      if (event.currentTarget !== binding.sessionPort) {
        return drop('not_the_session_port');
      }
      // 2. The origin, exactly: not `startsWith`, not case-folded. An RFC 6454
      //    serialized origin's host is already lowercase.
      if (event.origin !== binding.platformOrigin) {
        return drop('origin_not_the_platform');
      }
      // 3. The source, when the platform named one.
      if (binding.boundPeer !== undefined && event.source !== binding.boundPeer) {
        return drop('source_not_the_bound_peer');
      }
      // 4. The envelope.
      const data = event.data;
      if (typeof data !== 'object' || data === null || Array.isArray(data)) {
        return drop('malformed_envelope');
      }
      const envelope = data as Record<string, unknown>;
      if (envelope['protocol_version'] !== EXECUTOR_PROTOCOL_VERSION) {
        return drop('protocol_version_mismatch');
      }
      if (!isExecutorCommandType(envelope['type'])) {
        return drop('type_not_allowed');
      }
      if (
        typeof envelope['command_id'] !== 'string' ||
        envelope['command_id'].length === 0 ||
        typeof envelope['grant_id'] !== 'string' ||
        typeof envelope['epoch'] !== 'number'
      ) {
        return drop('malformed_envelope');
      }
      // The grant and epoch must be this session's. The server re-checks all
      // seven consented facts on every action; this is the cheap half that
      // stops a command for another grant from being dispatched at all.
      if (envelope['grant_id'] !== binding.grantId || envelope['epoch'] !== binding.epoch) {
        return drop('malformed_envelope');
      }
      // 5. The replay, last, so no earlier refusal burns an id.
      if (spent.has(envelope['command_id'])) {
        return drop('command_replayed');
      }
      spent.add(envelope['command_id']);
      accepted += 1;
      return {
        accepted: true,
        command: {
          protocol_version: EXECUTOR_PROTOCOL_VERSION,
          type: envelope['type'],
          command_id: envelope['command_id'],
          grant_id: envelope['grant_id'],
          epoch: envelope['epoch'],
          payload: envelope['payload'],
        },
      };
    },
    accepted(): number {
      return accepted;
    },
    drops(): Readonly<Record<ExecutorDropReason, number>> {
      return { ...drops };
    },
  };
}

/**
 * The hosts the executor may `fetch`, as the page itself computes them.
 *
 * The CSP is the enforcement — a browser refuses a `connect-src` violation
 * whatever this function says — and this is the *site-auditable* statement of
 * the same set, so a reader of this package can see what the executor is
 * allowed to talk to without reading a response header. It is deliberately a
 * **set equality** check rather than a membership test: a function that only
 * answered "is this host allowed" could not be used to show that nothing else
 * is.
 */
export function executorConnectSrcIsExactly(
  policy: readonly string[],
  expected: readonly string[],
): boolean {
  if (policy.length !== expected.length) {
    return false;
  }
  const sorted = [...policy].sort();
  const want = [...expected].sort();
  return sorted.every((value, index) => value === want[index]);
}
