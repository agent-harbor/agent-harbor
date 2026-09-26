/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * **Grant restore, by client class** (TPWI M13 deliverable 2; spec lines
 * 3240-3249).
 *
 * > A **public** client stores only a **non-authorizing grant reference** in
 * > (partitioned) page state — never a reusable credential; on reload the embed
 * > revalidates it against AH and mints a **fresh** proof-of-possession relay
 * > token (entering `grant_known_but_not_attached` → `reauth_required` as
 * > needed). A **confidential** client's backend grant credential creates a
 * > fresh session server-side. The page never holds anything that survives as a
 * > bearer. **The grant reference alone is never sufficient to start or restore
 * > a session** — it is only a lookup handle […].
 *
 * # "Never sufficient" is a negative, so it is made structural
 *
 * Two things make that structural rather than only tested:
 *
 * * {@link GrantReference} carries **no** token material, and its `Symbol`-keyed
 *   brand means a plain object cannot be passed where one is expected.
 * * **No path through this module reaches a session without the round trip.**
 *   There is no function taking a {@link GrantReference} and returning a
 *   session; the only entry points are {@link restorePublicClient} and
 *   {@link restoreConfidentialClient}, and each has exactly *one* source for an
 *   outcome — the second argument, which performs it.
 *
 * The corresponding **positive** control lives in the tests, on the same axis
 * and one variable apart: the *same* reference, revalidated, reaches
 * `session_active`.
 *
 * # What this is not
 *
 * Stated because it would otherwise be read as more than it is. This is the
 * **site's own code**, so it is a *contract*, not a boundary against the site:
 * {@link publicClientAttachment} is exported, and a page determined to fabricate
 * an attachment can call it. Nothing in a browser can stop that, and nothing
 * here pretends to.
 *
 * What it buys is that an SDK integration cannot **accidentally** restore a
 * session from a stored reference, and an SDK that did so would have to be
 * visibly rewritten to. The value that actually authorizes anything — a *fresh*
 * proof-of-possession relay token, minted by the platform against a revalidated
 * reference — is not in this module at all, and the server is where its absence
 * is fatal. The page-side rule and the server-side rule are the same rule seen
 * from two ends; only one of them is a boundary.
 */

import { SdkStateMachine, type ClientClass, type SdkErrorCode, type SdkState } from './state.js';

/** The brand that makes a grant reference unforgeable by structural typing. */
const GRANT_REFERENCE_BRAND: unique symbol = Symbol('ah.grantReference');

/**
 * A **non-authorizing** handle to a grant, safe to keep in partitioned page
 * state.
 *
 * What it is: an opaque lookup key. What it is **not**: a bearer token, a relay
 * token, a DPoP key, or anything a server would accept on its own. The type
 * deliberately has no `token`, `secret` or `credential` member, and
 * `t_sdk_state_machine_contract` asserts that by name — a field added later
 * would have to be added to that assertion too.
 */
export interface GrantReference {
  readonly [GRANT_REFERENCE_BRAND]: true;
  /** Which client the reference belongs to. */
  readonly clientId: string;
  /** The opaque handle. Authorizes nothing. */
  readonly handle: string;
  /** The grant epoch the reference was stored at, for staleness reporting. */
  readonly epochAtStore: number;
}

/** Build a grant reference from what the page stored. */
export function grantReference(
  clientId: string,
  handle: string,
  epochAtStore: number,
): GrantReference {
  return { [GRANT_REFERENCE_BRAND]: true, clientId, handle, epochAtStore };
}

/** The brand that makes a relay attachment unconstructable outside this module. */
const ATTACHMENT_BRAND: unique symbol = Symbol('ah.relayAttachment');

/**
 * Proof that the platform created a session for this page load.
 *
 * For a **public** client this wraps a *fresh* proof-of-possession relay token,
 * minted by the platform in response to a revalidation of the reference. For a
 * **confidential** client it wraps the server-created session's id — the page
 * never sees a credential at all.
 *
 * It cannot be constructed outside this module: the brand is a module-private
 * `unique symbol`. So "the reference alone never starts a session" is enforced
 * by there being no way to produce this value from a reference.
 */
export interface RelayAttachment {
  readonly [ATTACHMENT_BRAND]: true;
  readonly sessionId: string;
  /** Which class of client this attachment was minted for. */
  readonly clientClass: ClientClass;
  /**
   * Whether the page holds the proof-of-possession key.
   *
   * `true` only for a public client, whose embed holds a **non-extractable**
   * key; `false` for a confidential client, whose session exists entirely
   * server-side.
   */
  readonly pageHoldsPopKey: boolean;
}

/** What a revalidation concluded. */
export type RevalidationOutcome =
  /** A fresh session exists. */
  | { readonly kind: 'attached'; readonly attachment: RelayAttachment }
  /** The user must re-authenticate before the grant can be used again. */
  | { readonly kind: 'reauth_required' }
  /** The grant's terms changed; consent must be renewed. */
  | { readonly kind: 'reconsent_required' }
  /** A typed failure. */
  | { readonly kind: 'failed'; readonly code: SdkErrorCode };

/**
 * The platform round-trip a **public** client must perform.
 *
 * Takes the reference and returns an outcome. It is an argument rather than an
 * import so a test can drive every branch, and so the page cannot be written
 * with the call omitted: `restorePublicClient` has no other source for an
 * attachment.
 */
export type PublicClientRevalidator = (reference: GrantReference) => Promise<RevalidationOutcome>;

/**
 * The **confidential** client's backend creating a session server-side.
 *
 * Takes the reference and returns an outcome. The page supplies no credential
 * and receives none: the backend holds the grant credential, and what comes back
 * is a session id.
 */
export type ConfidentialBackendSessionFactory = (
  reference: GrantReference,
) => Promise<RevalidationOutcome>;

/**
 * Mint an attachment for a public client.
 *
 * Exported so a *revalidator implementation* — which is the platform transport,
 * not the page — can produce one. It takes the fresh PoP token explicitly and
 * refuses an empty one, so an implementation that forgot to mint cannot produce
 * an attachment by accident.
 */
export function publicClientAttachment(
  sessionId: string,
  freshPopRelayToken: string,
): RelayAttachment {
  if (freshPopRelayToken.length === 0) {
    throw new Error(
      'a public client attachment requires a FRESH proof-of-possession relay token; the grant ' +
        'reference authorizes nothing on its own',
    );
  }
  return {
    [ATTACHMENT_BRAND]: true,
    sessionId,
    clientClass: 'public',
    pageHoldsPopKey: true,
  };
}

/** Mint an attachment for a confidential client's server-created session. */
export function confidentialClientAttachment(sessionId: string): RelayAttachment {
  return {
    [ATTACHMENT_BRAND]: true,
    sessionId,
    clientClass: 'confidential',
    pageHoldsPopKey: false,
  };
}

/** What a restore produced. */
export interface RestoreResult {
  readonly state: SdkState;
  readonly attachment: RelayAttachment | null;
}

/** Drive `machine` from an outcome, and report what happened. */
function applyOutcome(machine: SdkStateMachine, outcome: RevalidationOutcome): RestoreResult {
  switch (outcome.kind) {
    case 'attached':
      machine.apply({ type: 'grant_revalidated' });
      machine.apply({ type: 'session_started' });
      return { state: machine.state, attachment: outcome.attachment };
    case 'reauth_required':
      machine.apply({ type: 'reauth_required' });
      return { state: machine.state, attachment: null };
    case 'reconsent_required':
      machine.apply({ type: 'reconsent_required' });
      return { state: machine.state, attachment: null };
    case 'failed':
      machine.apply({ type: 'failed', code: outcome.code });
      return { state: machine.state, attachment: null };
  }
}

/**
 * Restore a **public** client's session from a stored reference.
 *
 * The reference moves the machine to `grant_known_but_not_attached` and no
 * further; only the revalidator's answer can move it on. There is no branch in
 * which an attachment appears without `revalidate` having been called.
 */
export async function restorePublicClient(
  machine: SdkStateMachine,
  reference: GrantReference,
  revalidate: PublicClientRevalidator,
): Promise<RestoreResult> {
  machine.apply({ type: 'grant_reference_found' });
  const outcome = await revalidate(reference);
  if (outcome.kind === 'attached' && outcome.attachment.clientClass !== 'public') {
    throw new Error(
      'a public-client restore was handed a confidential-client attachment; the two classes ' +
        'create sessions by different mechanisms and must not be interchanged',
    );
  }
  return applyOutcome(machine, outcome);
}

/**
 * Restore a **confidential** client's session.
 *
 * The backend creates the session; the page's part is to learn that it exists.
 * The same structural rule holds — the reference reaches
 * `grant_known_but_not_attached` and the backend's answer is the only thing that
 * moves it on — but the attachment carries no page-held key, because there is
 * none.
 */
export async function restoreConfidentialClient(
  machine: SdkStateMachine,
  reference: GrantReference,
  createServerSession: ConfidentialBackendSessionFactory,
): Promise<RestoreResult> {
  machine.apply({ type: 'grant_reference_found' });
  const outcome = await createServerSession(reference);
  if (outcome.kind === 'attached' && outcome.attachment.clientClass !== 'confidential') {
    throw new Error(
      'a confidential-client restore was handed a public-client attachment; a confidential ' +
        "client's session is created server-side and the page holds no key",
    );
  }
  return applyOutcome(machine, outcome);
}

/**
 * The members a grant reference may carry.
 *
 * Transcribed here so `t_sdk_state_machine_contract` can assert the stored shape
 * against a literal rather than against the type it is testing. A member added
 * to {@link GrantReference} has to be added here too, which is the prompt to ask
 * whether it is a credential.
 */
export const GRANT_REFERENCE_MEMBERS: readonly string[] = ['clientId', 'handle', 'epochAtStore'];
