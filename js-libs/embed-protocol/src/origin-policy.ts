/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The embed's **verified-origin list**, and the rule that an absent one refuses
 * everything.
 *
 * TPWI **M12** (M11 residual 1). Normative source:
 * `platform/specs/Third-Party-Web-Integration.md` lines 1699-1707.
 *
 * # What M11 left open
 *
 * `EmbedChannelConfig.verifiedOrigins` was injected and M11 did not say where
 * the relay app got it. It cannot travel in the HTML — the relay document's body
 * is a constant template with a single nonce substitution, and widening it would
 * re-open the "one client's data in another client's document" hazard — and a
 * cross-origin child has no API for reading its own response headers, so the
 * `frame-ancestors` header the server already sends is not readable from script.
 *
 * M12 adds the embed-origin-only endpoint
 * ({@link EMBED_ORIGIN_LIST_ROUTE_TEMPLATE}) and this module is the browser half
 * of it.
 *
 * # Absent is not permissive
 *
 * The dangerous default is not "we forgot to fetch the list" — it is "we
 * fetched it, it failed, and we carried on". An embed with no list must refuse
 * **every** `init`, *including one from a genuinely registered origin*, because
 * with no list it cannot tell the two apart. That is why
 * {@link EmbedOriginPolicy} is a type the channel either has or does not, rather
 * than an array that can be empty: an empty array is a list that admits nothing,
 * which is *accidentally* right, and an accidental safety property is one an
 * optimisation removes.
 *
 * # Stale versions are refused, not used
 *
 * `origin_policy_version` is monotonic server-side (M4 bumps it on every
 * re-verification failure and every origin-set edit). The embed therefore
 * refuses any list whose version is **below the highest it has ever seen** —
 * which is what makes a replayed or cached older list unusable, including one an
 * intermediary served from a cache that ignored `no-store`.
 *
 * # Total over untrusted input
 *
 * {@link EmbedOriginPolicyStore.accept} takes `unknown`. The response comes over
 * the network and may be anything: a huge string, a deeply nested object, an
 * array with a throwing accessor. It goes through the same
 * {@link checkStructuralBounds} walk every `postMessage` payload does — iterative,
 * with a node budget — and every read is an own-property read with a length cap.
 * No input makes it throw, and none makes it allocate without bound.
 */

import {
  DEFAULT_STRUCTURAL_LIMITS,
  type StructuralLimits,
  checkStructuralBounds,
  isPlainObject,
  readIdentifier,
} from './protocol.js';

/** The route the platform serves the list at. The single declaration. */
export const EMBED_ORIGIN_LIST_ROUTE_TEMPLATE = '/tp/{client_id}/embed/origins';

/**
 * The most origins one client may have registered.
 *
 * Matches the `verified_origins` field's `max_items` in the M1 contract row. A
 * response claiming more is refused rather than truncated: a truncated origin
 * list is a list whose sender and receiver disagree about what is allowed.
 */
export const MAX_VERIFIED_ORIGINS = 64;

/** The longest a serialized origin may be. */
export const MAX_ORIGIN_LENGTH = 256;

/** The client's verified-origin list, as the platform delivered it. */
export interface EmbedOriginPolicy {
  /** The client the list belongs to. */
  readonly clientId: string;
  /** The origins, exactly as registered (`https://host[:port]`). */
  readonly verifiedOrigins: readonly string[];
  /** The monotonic version the list is current under. */
  readonly originPolicyVersion: number;
}

/** Why a delivered list was not usable. */
export type OriginPolicyRefusal =
  /** The response was absent, or the fetch failed. */
  | 'unavailable'
  /** The response is not the declared shape. */
  | 'malformed'
  /** The list is for a different client than this document was served for. */
  | 'wrong_client'
  /** The list is empty. An embed with no admissible origin admits nothing. */
  | 'empty'
  /** The list is older than one this embed has already seen. */
  | 'stale_policy_version';

/** The outcome of accepting a delivered list. */
export type OriginPolicyResult =
  | { readonly ok: true; readonly policy: EmbedOriginPolicy }
  | { readonly ok: false; readonly reason: OriginPolicyRefusal };

/** The path the list is fetched from, for one client. */
export function embedOriginListPath(clientId: string): string {
  return EMBED_ORIGIN_LIST_ROUTE_TEMPLATE.replace('{client_id}', clientId);
}

/**
 * The embed's origin-policy state.
 *
 * One instance per document, constructed with the `client_id` the document was
 * **served for** — server state, never a value from a message. Everything it
 * accepts is checked against that.
 */
export class EmbedOriginPolicyStore {
  private readonly clientId: string;
  private readonly limits: StructuralLimits;
  private highestSeen = 0;
  private policy: EmbedOriginPolicy | undefined;

  constructor(clientId: string, limits: StructuralLimits = DEFAULT_STRUCTURAL_LIMITS) {
    this.clientId = clientId;
    this.limits = limits;
  }

  /** The current list, or `undefined` when the embed has none. */
  current(): EmbedOriginPolicy | undefined {
    return this.policy;
  }

  /** The highest `origin_policy_version` this embed has ever observed. */
  highestSeenVersion(): number {
    return this.highestSeen;
  }

  /**
   * Record that the platform reports `version` as current.
   *
   * Called with any `origin_policy_version` the embed learns from the platform
   * — a refusal, a bootstrap response, a re-fetch. A version **above** the one
   * the held list was fetched under **invalidates** that list: the origin set
   * has moved and the held copy describes a policy that no longer applies.
   * Invalidating rather than keeping is the fail-closed direction, because the
   * bump may have been a *removal*.
   */
  observeCurrentVersion(version: number): void {
    if (!isUsableVersion(version)) return;
    if (version > this.highestSeen) {
      this.highestSeen = version;
    }
    if (this.policy !== undefined && this.policy.originPolicyVersion < this.highestSeen) {
      this.policy = undefined;
    }
  }

  /**
   * Accept — or refuse — a delivered list.
   *
   * `response` is whatever the fetch produced, including `undefined` for a
   * failure. Order is cheapest-first and every step is a refusal rather than a
   * coercion.
   */
  accept(response: unknown): OriginPolicyResult {
    if (response === undefined || response === null) {
      return { ok: false, reason: 'unavailable' };
    }
    if (!checkStructuralBounds(response, this.limits) || !isPlainObject(response)) {
      return { ok: false, reason: 'malformed' };
    }
    const clientId = readIdentifier(response, 'client_id');
    if (clientId === undefined) {
      return { ok: false, reason: 'malformed' };
    }
    // EXACT equality against the id this DOCUMENT was served for. Not
    // `startsWith`, not case-insensitive: a list for `acme-staging` is not a
    // list for `acme`.
    if (clientId !== this.clientId) {
      return { ok: false, reason: 'wrong_client' };
    }
    const version = own(response, 'origin_policy_version');
    if (typeof version !== 'number' || !isUsableVersion(version)) {
      return { ok: false, reason: 'malformed' };
    }
    const origins = own(response, 'verified_origins');
    if (!Array.isArray(origins) || origins.length > MAX_VERIFIED_ORIGINS) {
      return { ok: false, reason: 'malformed' };
    }
    const verifiedOrigins: string[] = [];
    for (const origin of origins) {
      if (typeof origin !== 'string' || origin.length === 0 || origin.length > MAX_ORIGIN_LENGTH) {
        return { ok: false, reason: 'malformed' };
      }
      verifiedOrigins.push(origin);
    }
    if (verifiedOrigins.length === 0) {
      return { ok: false, reason: 'empty' };
    }
    // Monotonic. A list at or above the highest version seen is current; one
    // below it is a replay of a superseded policy and is refused rather than
    // used — the state the M11 residual names explicitly.
    if (version < this.highestSeen) {
      return { ok: false, reason: 'stale_policy_version' };
    }
    this.highestSeen = version;
    const policy: EmbedOriginPolicy = {
      clientId,
      verifiedOrigins,
      originPolicyVersion: version,
    };
    this.policy = policy;
    return { ok: true, policy };
  }
}

/** Whether a number is a usable monotonic version. */
function isUsableVersion(value: number): boolean {
  return Number.isSafeInteger(value) && value >= 0;
}

/** An own-property read that does not touch the prototype chain. */
function own(object: Record<string, unknown>, key: string): unknown {
  return Object.prototype.hasOwnProperty.call(object, key) ? object[key] : undefined;
}
