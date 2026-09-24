/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The embed SDK's **typed state machine and error taxonomy** (TPWI M13
 * deliverable 1; spec lines 3229-3239).
 *
 * > The SDK is a contract, not just the quick-start example. It exposes explicit
 * > states — `idle → connecting → consent_required → granted → session_active →
 * > paused(tab_hidden|reconnecting|tool_unavailable) → revoked|expired|error` —
 * > plus the restore states `grant_known_but_not_attached`, `reauth_required`
 * > and `reconsent_required`, and a typed error taxonomy […]. The illustrative
 * > snippet above is a quick-start, not the implementable contract.
 *
 * # What makes this a contract rather than a list of names
 *
 * A published enum of states is a *constant*, and this campaign's recurring
 * defect is a published constant that nothing enforces. Three things turn it
 * into a checkable contract:
 *
 * 1. **{@link transition} is the only way a state changes.** It is total over
 *    `{state, event}` and returns `null` for a transition that is not in the
 *    contract, so an illegal move is a refusal rather than an undefined one.
 * 2. **Every state is reachable *from the transition function*.**
 *    `t_sdk_state_machine_contract` walks the graph breadth-first from `idle`
 *    and asserts the reachable set **equals** {@link ALL_STATE_NAMES}. A state
 *    listed in the type and reachable by no event would be the shape M11's
 *    verification pass recorded as "a dead control that read as enforcement";
 *    here it is a test failure rather than a review note.
 * 3. **Every error code has an outcome.** {@link outcomeFor} is an exhaustive
 *    `switch` over {@link SdkErrorCode}, so an error added to the taxonomy
 *    without a state to land in does not compile. That is what enforces the nine
 *    constants: the taxonomy is a *function*, not a list.
 *
 * # Observability
 *
 * Every state is **observable** through {@link SdkStateMachine.snapshot} and
 * every change is delivered to subscribers. The snapshots are structurally
 * distinct — `paused` carries its reason and `error` carries its code — so a
 * site can distinguish "paused because the tab is hidden" from "paused because
 * the relay is reconnecting" without parsing a string.
 */

/** Why a session is paused (spec line 3232). */
export type PauseReason = 'tab_hidden' | 'reconnecting' | 'tool_unavailable';

/** Every pause reason, for a sweep. */
export const ALL_PAUSE_REASONS: readonly PauseReason[] = [
  'tab_hidden',
  'reconnecting',
  'tool_unavailable',
];

/**
 * The typed error taxonomy (spec lines 3235-3238).
 *
 * Nine codes. Each one has an outcome in {@link outcomeFor} and a producer in
 * {@link transition}; a code with neither would be a published constant nothing
 * checks.
 */
export type SdkErrorCode =
  | 'popup_blocked'
  | 'passkey_unsupported'
  | 'grant_expired'
  | 'grant_revoked'
  | 'relay_reconnecting'
  | 'tab_suspended'
  | 'tool_unavailable'
  | 'permission_denied'
  | 'provider_unsupported';

/** Every error code, in spec order. */
export const ALL_ERROR_CODES: readonly SdkErrorCode[] = [
  'popup_blocked',
  'passkey_unsupported',
  'grant_expired',
  'grant_revoked',
  'relay_reconnecting',
  'tab_suspended',
  'tool_unavailable',
  'permission_denied',
  'provider_unsupported',
];

/** Every state name the contract declares. */
export type SdkStateName =
  | 'idle'
  | 'connecting'
  | 'consent_required'
  | 'granted'
  | 'session_active'
  | 'paused'
  | 'grant_known_but_not_attached'
  | 'reauth_required'
  | 'reconsent_required'
  | 'revoked'
  | 'expired'
  | 'error';

/**
 * Every state name, transcribed independently of {@link SdkState}.
 *
 * The reachability sweep is driven from {@link transition}, and compared against
 * **this** list. Driving the sweep from the same source as the expectation would
 * make a deleted state invisible: the loop would shrink with it.
 */
export const ALL_STATE_NAMES: readonly SdkStateName[] = [
  'idle',
  'connecting',
  'consent_required',
  'granted',
  'session_active',
  'paused',
  'grant_known_but_not_attached',
  'reauth_required',
  'reconsent_required',
  'revoked',
  'expired',
  'error',
];

/**
 * The SDK's state.
 *
 * A discriminated union rather than a bare string, so `paused`'s reason and
 * `error`'s code are part of the state rather than a second field a caller has
 * to remember to read.
 */
export type SdkState =
  | { readonly name: 'idle' }
  | { readonly name: 'connecting' }
  | { readonly name: 'consent_required' }
  | { readonly name: 'granted' }
  | { readonly name: 'session_active' }
  | { readonly name: 'paused'; readonly reason: PauseReason }
  | { readonly name: 'grant_known_but_not_attached' }
  | { readonly name: 'reauth_required' }
  | { readonly name: 'reconsent_required' }
  | { readonly name: 'revoked' }
  | { readonly name: 'expired' }
  | { readonly name: 'error'; readonly code: SdkErrorCode };

/** How a client authenticates, which decides how a grant is restored. */
export type ClientClass = 'public' | 'confidential';

/**
 * Everything that can happen to the SDK.
 *
 * Deliberately named for the **event**, not for the target state: a machine
 * whose events are "go to X" has no contract, because every transition is legal
 * by construction.
 */
export type SdkEvent =
  /** `connect()` was called. */
  | { readonly type: 'connect' }
  /** The platform says this user has not consented to this grant. */
  | { readonly type: 'consent_required' }
  /** Consent completed and a grant exists. */
  | { readonly type: 'consent_granted' }
  /** A relay session attached. */
  | { readonly type: 'session_started' }
  /** The tab went to the background. */
  | { readonly type: 'tab_hidden' }
  /** The tab came back. */
  | { readonly type: 'tab_visible' }
  /** The relay socket dropped and is retrying. */
  | { readonly type: 'relay_disconnected' }
  /** The relay socket came back. */
  | { readonly type: 'relay_reconnected' }
  /** A registered tool stopped answering. */
  | { readonly type: 'tool_unavailable' }
  /** The tool came back. */
  | { readonly type: 'tool_available' }
  /**
   * A **non-authorizing** grant reference was found in page state.
   *
   * It is a lookup handle, never a credential — see `restore.ts`. Finding one
   * moves the machine to `grant_known_but_not_attached` and **no further**.
   */
  | { readonly type: 'grant_reference_found' }
  /**
   * The reference was revalidated against AH and a **fresh** proof-of-possession
   * relay token was minted (public client), or the backend created a session
   * server-side (confidential client).
   */
  | { readonly type: 'grant_revalidated' }
  /** Revalidation says the user must re-authenticate. */
  | { readonly type: 'reauth_required' }
  /** Revalidation says the grant's terms changed and consent must be renewed. */
  | { readonly type: 'reconsent_required' }
  /** Re-authentication completed. */
  | { readonly type: 'reauth_completed' }
  /** A typed failure. */
  | { readonly type: 'failed'; readonly code: SdkErrorCode }
  /** The site tore the SDK down. */
  | { readonly type: 'reset' };

/**
 * Where a typed error lands.
 *
 * **This is what enforces the taxonomy.** An exhaustive `switch`: a code added
 * to {@link SdkErrorCode} without a case here fails to compile, so a published
 * error constant cannot exist without a state it produces. Five of the nine are
 * *not* the `error` state, because the contract's own states already describe
 * them better — a revoked grant is `revoked`, not "an error that happens to say
 * revoked".
 */
export function outcomeFor(code: SdkErrorCode): SdkState {
  switch (code) {
    case 'grant_expired':
      return { name: 'expired' };
    case 'grant_revoked':
      return { name: 'revoked' };
    case 'relay_reconnecting':
      return { name: 'paused', reason: 'reconnecting' };
    case 'tab_suspended':
      return { name: 'paused', reason: 'tab_hidden' };
    case 'tool_unavailable':
      return { name: 'paused', reason: 'tool_unavailable' };
    case 'popup_blocked':
    case 'passkey_unsupported':
    case 'permission_denied':
    case 'provider_unsupported':
      return { name: 'error', code };
  }
}

/**
 * Which states each typed error may arrive in.
 *
 * **Per code, not a single list**, and that is a correction the reachability
 * walk in `t_sdk_state_machine_contract` forced. With one list covering every
 * state, `failed({code: 'tab_suspended'})` was legal in `idle` — it produced
 * `paused(tab_hidden)`, from which `tab_visible` resumed into `session_active`.
 * The machine could therefore reach a live session **without a grant**, through
 * an error. A single permissive list is exactly the "published constant that is
 * not a check" shape: the taxonomy existed, and nothing said where each member
 * could come from.
 *
 * Read as a contract: the three pause-producing codes are properties of a
 * *running session* and exist nowhere else; the two grant codes apply wherever a
 * grant does; the ceremony codes apply during a ceremony.
 */
const FAILURE_SOURCES: Record<SdkErrorCode, readonly SdkStateName[]> = {
  // Raised by a popup the browser refused to open, which only happens while a
  // consent or re-auth ceremony is being started.
  popup_blocked: ['connecting', 'consent_required', 'reconsent_required', 'reauth_required'],
  // Transport B's authenticator is unavailable — same window.
  passkey_unsupported: ['connecting', 'consent_required', 'reconsent_required', 'reauth_required'],
  // The provider cannot be used at all; known before a grant exists.
  provider_unsupported: ['connecting', 'consent_required'],
  // The user or their org said no. Reachable during a ceremony and afterwards,
  // because a policy change can withdraw permission mid-session.
  permission_denied: ['connecting', 'consent_required', 'granted', 'session_active', 'paused'],
  // The grant codes apply wherever a grant does — including the restore states,
  // where the stored reference may name a grant that has since lapsed.
  grant_expired: [
    'granted',
    'session_active',
    'paused',
    'grant_known_but_not_attached',
    'reauth_required',
    'reconsent_required',
  ],
  grant_revoked: [
    'granted',
    'session_active',
    'paused',
    'grant_known_but_not_attached',
    'reauth_required',
    'reconsent_required',
  ],
  // The three pause-producing codes are properties of a RUNNING session. This
  // is the narrowing: a socket cannot be reconnecting, a tab cannot be
  // suspended out from under a session, and a tool cannot go away, before there
  // is a session for any of it to happen to.
  relay_reconnecting: ['session_active'],
  tab_suspended: ['session_active'],
  tool_unavailable: ['session_active'],
};

/** Whether `code` may be raised from `state`. */
export function failureIsRaisableFrom(state: SdkStateName, code: SdkErrorCode): boolean {
  return FAILURE_SOURCES[code].includes(state);
}

/**
 * Terminal states: only `reset` leaves them.
 *
 * **Defence in depth, and currently an equivalent mutant.** The census recorded
 * that emptying this list leaves the whole suite green, and that is not a gap in
 * the tests — it is true of the code. Two other things already refuse every
 * event in a terminal state: `FAILURE_SOURCES` lists no terminal state, so a
 * `failed` event is refused there, and {@link transition}'s `switch` has
 * explicit `revoked | expired | error` arms that return `null`. No behavioural
 * test can distinguish this early return from its absence.
 *
 * It is kept rather than deleted because it is the containment for a mistake the
 * other two cannot make impossible: adding `'expired'` to a `FAILURE_SOURCES`
 * list would otherwise resurrect a terminal state through the error path. The
 * *pre-emption* is asserted — `t_sdk_state_machine_contract` checks that no
 * terminal state appears in any failure-source list — so the redundancy is a
 * checked property rather than a coincidence.
 */
const TERMINAL: readonly SdkStateName[] = ['revoked', 'expired', 'error'];

/** The terminal states, for the contract test's pre-emption assertion. */
export const TERMINAL_STATES: readonly SdkStateName[] = TERMINAL;

/**
 * Apply `event` to `state`.
 *
 * Returns the next state, or `null` when the transition is **not in the
 * contract**. Total over every `{state, event}` pair: there is no input for
 * which this throws, which matters because the events are driven by the browser
 * (visibility changes, socket errors) and by the relay, not only by the site.
 */
export function transition(state: SdkState, event: SdkEvent): SdkState | null {
  // `reset` is legal everywhere, including the terminal states. It is the only
  // thing that is, which is what makes them terminal.
  if (event.type === 'reset') return { name: 'idle' };
  if (TERMINAL.includes(state.name)) return null;

  if (event.type === 'failed') {
    return failureIsRaisableFrom(state.name, event.code) ? outcomeFor(event.code) : null;
  }

  switch (state.name) {
    case 'idle':
      if (event.type === 'connect') return { name: 'connecting' };
      // A stored reference is found before anything is connected; it authorizes
      // nothing, so it moves the machine to the "known but not attached" state
      // and no further.
      if (event.type === 'grant_reference_found') {
        return { name: 'grant_known_but_not_attached' };
      }
      return null;

    case 'connecting':
      if (event.type === 'consent_required') return { name: 'consent_required' };
      if (event.type === 'consent_granted') return { name: 'granted' };
      if (event.type === 'grant_reference_found') {
        return { name: 'grant_known_but_not_attached' };
      }
      return null;

    case 'consent_required':
      if (event.type === 'consent_granted') return { name: 'granted' };
      return null;

    case 'granted':
      if (event.type === 'session_started') return { name: 'session_active' };
      return null;

    case 'session_active':
      if (event.type === 'tab_hidden') return { name: 'paused', reason: 'tab_hidden' };
      if (event.type === 'relay_disconnected') return { name: 'paused', reason: 'reconnecting' };
      if (event.type === 'tool_unavailable') {
        return { name: 'paused', reason: 'tool_unavailable' };
      }
      if (event.type === 'reconsent_required') return { name: 'reconsent_required' };
      if (event.type === 'reauth_required') return { name: 'reauth_required' };
      return null;

    case 'paused':
      // Each pause reason is cleared by its OWN event. A `tab_visible` while
      // paused for a dropped socket is not a resume — that asymmetry is the
      // whole reason the reason is part of the state.
      if (state.reason === 'tab_hidden' && event.type === 'tab_visible') {
        return { name: 'session_active' };
      }
      if (state.reason === 'reconnecting' && event.type === 'relay_reconnected') {
        return { name: 'session_active' };
      }
      if (state.reason === 'tool_unavailable' && event.type === 'tool_available') {
        return { name: 'session_active' };
      }
      if (event.type === 'reauth_required') return { name: 'reauth_required' };
      if (event.type === 'reconsent_required') return { name: 'reconsent_required' };
      return null;

    case 'grant_known_but_not_attached':
      // **The reference alone never starts or restores a session.** There is no
      // event here that reaches `session_active` without passing through
      // `grant_revalidated`, which `restore.ts` can only emit after the platform
      // has revalidated the reference.
      if (event.type === 'grant_revalidated') return { name: 'granted' };
      if (event.type === 'reauth_required') return { name: 'reauth_required' };
      if (event.type === 'reconsent_required') return { name: 'reconsent_required' };
      return null;

    case 'reauth_required':
      if (event.type === 'reauth_completed') return { name: 'grant_known_but_not_attached' };
      if (event.type === 'reconsent_required') return { name: 'reconsent_required' };
      return null;

    case 'reconsent_required':
      // Re-consent is a full consent ceremony: it does not shortcut back into a
      // session, it produces a new grant.
      if (event.type === 'consent_granted') return { name: 'granted' };
      return null;

    // Handled above, but the `switch` is exhaustive so a state added later
    // without a case is a compile error rather than a silent `null`.
    case 'revoked':
    case 'expired':
    case 'error':
      return null;
  }
}

/** A state, rendered for a site's own logging and UI. */
export interface SdkSnapshot {
  readonly state: SdkStateName;
  readonly pauseReason: PauseReason | null;
  readonly errorCode: SdkErrorCode | null;
  /** Whether tool calls may flow right now. */
  readonly sessionIsLive: boolean;
  /** Whether the site must do something for the machine to move. */
  readonly needsUserAction: boolean;
}

/** Render a state as the site observes it. */
export function snapshotOf(state: SdkState): SdkSnapshot {
  return {
    state: state.name,
    pauseReason: state.name === 'paused' ? state.reason : null,
    errorCode: state.name === 'error' ? state.code : null,
    sessionIsLive: state.name === 'session_active',
    needsUserAction:
      state.name === 'consent_required' ||
      state.name === 'reauth_required' ||
      state.name === 'reconsent_required',
  };
}

/** A subscriber to state changes. */
export type SdkStateListener = (snapshot: SdkSnapshot, state: SdkState) => void;

/** Why an event was not applied. */
export class IllegalTransitionError extends Error {
  constructor(
    readonly from: SdkStateName,
    readonly event: SdkEvent['type'],
  ) {
    super(`\`${event}\` is not a transition out of \`${from}\``);
    this.name = 'IllegalTransitionError';
  }
}

/**
 * The SDK's state, with observation.
 *
 * Holds no credential and performs no I/O: it is the contract, and `restore.ts`
 * and the transport drive it. That separation is what lets the whole state graph
 * be exercised in a test without a network.
 */
export class SdkStateMachine {
  #state: SdkState = { name: 'idle' };
  readonly #listeners = new Set<SdkStateListener>();
  readonly #history: SdkSnapshot[] = [];

  /** The current state. */
  get state(): SdkState {
    return this.#state;
  }

  /** The current state, as the site observes it. */
  snapshot(): SdkSnapshot {
    return snapshotOf(this.#state);
  }

  /** Every snapshot this machine has been in, oldest first. */
  history(): readonly SdkSnapshot[] {
    return this.#history;
  }

  /** Observe every state change. Returns an unsubscribe function. */
  subscribe(listener: SdkStateListener): () => void {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  }

  /**
   * Apply `event`.
   *
   * Throws {@link IllegalTransitionError} for a transition the contract does not
   * contain — rather than ignoring it, because a silently-dropped event is a
   * machine that appears to work and is in the wrong state.
   */
  apply(event: SdkEvent): SdkState {
    const next = transition(this.#state, event);
    if (next === null) throw new IllegalTransitionError(this.#state.name, event.type);
    this.#state = next;
    const snapshot = this.snapshot();
    this.#history.push(snapshot);
    for (const listener of this.#listeners) listener(snapshot, next);
    return next;
  }

  /** Whether `event` would be accepted right now. */
  accepts(event: SdkEvent): boolean {
    return transition(this.#state, event) !== null;
  }
}
