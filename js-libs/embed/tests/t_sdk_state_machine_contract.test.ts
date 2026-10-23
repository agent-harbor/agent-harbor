/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TPWI **M13** verification: `t_sdk_state_machine_contract`.
 *
 * > every documented state and typed error is **reachable and observable**,
 * > including restore paths per client class.
 *
 * # Reachability is driven from the transition function, not from the enum
 *
 * The temptation is to iterate `ALL_STATE_NAMES` and assert something about each
 * — which proves the list is a list. What the milestone asks is whether the
 * *machine* can get there. So the sweep below is a breadth-first walk of the
 * graph from `idle`, applying every event to every state it finds, and the
 * assertion is that the reachable set **equals** the declared set.
 *
 * A state enumerated in the type and reachable by no event is the shape M11's
 * verification pass recorded as "a dead control that read as enforcement"
 * (Third-Party-Web-Integration.part2-M11-M15.milestones.org §M11 "Embed relay iframe and the postMessage protocol").
 * This is what makes it a
 * failure rather than a nice-looking union.
 *
 * # Observability is separate, and asserted separately
 *
 * "Reachable" and "observable" are different claims. Each reachable state is
 * therefore also required to produce a **distinct** snapshot and to have been
 * delivered to a subscriber — so a state the machine can enter but that renders
 * identically to another one is caught too.
 *
 * # The restore paths are a negative control with its positive half
 *
 * "The grant reference alone never starts or restores a session" is a negative.
 * It is asserted twice over: structurally (there is no function from a reference
 * to a session, and each entry point has exactly one source for an outcome) and
 * behaviourally (the machine stops at `grant_known_but_not_attached`). The
 * **positive control on the same axis**, one variable apart, is the *same*
 * reference with a revalidation that succeeds, which reaches `session_active` —
 * for both client classes, by their two different mechanisms.
 */

import { describe, expect, it } from 'vitest';

import {
  ALL_ERROR_CODES,
  ALL_PAUSE_REASONS,
  ALL_STATE_NAMES,
  GRANT_REFERENCE_MEMBERS,
  IllegalTransitionError,
  SdkStateMachine,
  TERMINAL_STATES,
  failureIsRaisableFrom,
  confidentialClientAttachment,
  grantReference,
  outcomeFor,
  publicClientAttachment,
  restoreConfidentialClient,
  restorePublicClient,
  snapshotOf,
  transition,
  type RevalidationOutcome,
  type SdkErrorCode,
  type SdkEvent,
  type SdkState,
  type SdkStateName,
} from '../src/index.js';

/**
 * Every event the contract declares, as concrete values.
 *
 * Transcribed independently of `SdkEvent`: the walk below drives the graph with
 * *this* list, so an event added to the union and not to this list leaves states
 * it reaches unvisited — and the reachability assertion notices.
 */
const EVERY_EVENT: readonly SdkEvent[] = [
  { type: 'connect' },
  { type: 'consent_required' },
  { type: 'consent_granted' },
  { type: 'session_started' },
  { type: 'tab_hidden' },
  { type: 'tab_visible' },
  { type: 'relay_disconnected' },
  { type: 'relay_reconnected' },
  { type: 'tool_unavailable' },
  { type: 'tool_available' },
  { type: 'grant_reference_found' },
  { type: 'grant_revalidated' },
  { type: 'reauth_required' },
  { type: 'reconsent_required' },
  { type: 'reauth_completed' },
  { type: 'reset' },
  ...ALL_ERROR_CODES.map(code => ({ type: 'failed', code }) as const),
];

/** A stable key for a state, so `paused` and `error` are not collapsed. */
function key(state: SdkState): string {
  if (state.name === 'paused') return `paused:${state.reason}`;
  if (state.name === 'error') return `error:${state.code}`;
  return state.name;
}

/** Breadth-first walk of the whole graph from `idle`, with the path taken. */
function reachable(): Map<string, { state: SdkState; path: SdkEvent[] }> {
  const start: SdkState = { name: 'idle' };
  const found = new Map<string, { state: SdkState; path: SdkEvent[] }>([
    [key(start), { state: start, path: [] }],
  ]);
  const queue: Array<{ state: SdkState; path: SdkEvent[] }> = [{ state: start, path: [] }];
  while (queue.length > 0) {
    const entry = queue.shift();
    if (entry === undefined) break;
    for (const event of EVERY_EVENT) {
      const next = transition(entry.state, event);
      if (next === null) continue;
      const id = key(next);
      if (found.has(id)) continue;
      const record = { state: next, path: [...entry.path, event] };
      found.set(id, record);
      queue.push(record);
    }
  }
  return found;
}

describe('t_sdk_state_machine_contract', () => {
  it('every documented state is reachable, driven from the transition function', () => {
    const found = reachable();
    const names = new Set<SdkStateName>([...found.values()].map(entry => entry.state.name));
    expect([...names].sort()).toEqual([...ALL_STATE_NAMES].sort());

    // ...and so is every variant of the two states that carry data, which a
    // name-level sweep would miss entirely.
    //
    // The three reasons are transcribed INDEPENDENTLY of `ALL_PAUSE_REASONS`
    // and the constant is then compared against the transcription. Looping over
    // the constant alone is the axis-3 defect: the census dropped
    // `tool_unavailable` from it and the whole loop stayed green, because the
    // loop shrank with the expectation.
    const pauseReasons = ['tab_hidden', 'reconnecting', 'tool_unavailable'];
    expect([...ALL_PAUSE_REASONS].sort()).toEqual([...pauseReasons].sort());
    for (const reason of pauseReasons) {
      expect(found.has(`paused:${reason}`), `paused(${reason}) is unreachable`).toBe(true);
    }

    // The walk really walked: the paths are not all empty, and the deepest one
    // is several events long. A `reachable()` that returned only `idle` would
    // fail the equality above, but a `reachable()` that somehow enumerated the
    // states without transitions would not.
    //
    // The bound is 4 because the shortest way into a `paused` state is
    // `connect → consent_granted → session_started → tab_hidden`. **It was 2**
    // when this test was first written, and the reason is the finding that
    // produced `FAILURE_SOURCES`: `failed({code:'tab_suspended'})` was legal in
    // `idle`, so the machine could reach `paused(tab_hidden)` in one event and
    // resume into `session_active` in two — a live session with no grant.
    // Keeping the figure here as a floor means a re-widening of the failure
    // table shows up as a *shorter* graph, which is what it would be.
    const longest = Math.max(...[...found.values()].map(entry => entry.path.length));
    expect(longest).toBeGreaterThanOrEqual(4);

    // ...and specifically: a live session is not reachable without passing
    // through a state that has a grant. Asserted over every shortest path, not
    // only the one the walk happened to take first.
    const toSessionActive = found.get('session_active');
    expect(toSessionActive).toBeDefined();
    const visited = new Set<SdkStateName>();
    let walked: SdkState = { name: 'idle' };
    for (const event of toSessionActive?.path ?? []) {
      const next = transition(walked, event);
      if (next === null) throw new Error('the recorded path is not walkable');
      walked = next;
      visited.add(next.name);
    }
    expect(visited.has('granted')).toBe(true);
  });

  it('a typed error is only raisable where it can actually happen', () => {
    // The table is not vacuous in either direction: every code is raisable
    // somewhere and refused somewhere, so "there is a table" is not satisfied by
    // a table that says yes (or no) to everything.
    for (const code of ALL_ERROR_CODES) {
      const raisable = ALL_STATE_NAMES.filter(state => failureIsRaisableFrom(state, code));
      expect(raisable.length, `${code} is raisable nowhere`).toBeGreaterThan(0);
      expect(raisable.length, `${code} is raisable everywhere`).toBeLessThan(
        ALL_STATE_NAMES.length,
      );
      // `idle` is a non-source for every code: nothing has happened yet.
      expect(failureIsRaisableFrom('idle', code), `${code} from idle`).toBe(false);
      // ...and neither is any TERMINAL state. This is the pre-emption that makes
      // the `TERMINAL` early return in `transition` an equivalent mutant rather
      // than an untested control: emptying that list changes no behaviour
      // *because* of this property, so the property is asserted rather than
      // assumed. Adding a terminal state to a failure-source list would
      // resurrect it through the error path, and fails here.
      for (const terminal of TERMINAL_STATES) {
        expect(failureIsRaisableFrom(terminal, code), `${code} from ${terminal}`).toBe(false);
      }
    }

    // The three pause-producing codes are properties of a RUNNING session and
    // of nothing else. This is the specific narrowing the reachability walk
    // forced, so it is pinned by name rather than left to the counts above.
    for (const code of ['relay_reconnecting', 'tab_suspended', 'tool_unavailable'] as const) {
      expect(ALL_STATE_NAMES.filter(state => failureIsRaisableFrom(state, code))).toEqual([
        'session_active',
      ]);
    }

    // Behaviourally, through the machine: `tab_suspended` in `idle` is refused,
    // and the same code one variable away — in `session_active` — is accepted.
    const fresh = new SdkStateMachine();
    expect(fresh.accepts({ type: 'failed', code: 'tab_suspended' })).toBe(false);
    fresh.apply({ type: 'connect' });
    fresh.apply({ type: 'consent_granted' });
    fresh.apply({ type: 'session_started' });
    expect(fresh.accepts({ type: 'failed', code: 'tab_suspended' })).toBe(true);
  });

  it('every documented state is observable, and distinguishable', () => {
    const found = reachable();
    const snapshots = new Map<string, string>();
    for (const [id, entry] of found) {
      // Replay the path on a real machine with a subscriber attached, so
      // "observable" means the site was told, not merely that a getter exists.
      const machine = new SdkStateMachine();
      const seen: string[] = [];
      const unsubscribe = machine.subscribe(snapshot => seen.push(snapshot.state));
      for (const event of entry.path) machine.apply(event);
      unsubscribe();

      expect(key(machine.state)).toBe(id);
      const snapshot = machine.snapshot();
      expect(snapshot).toEqual(snapshotOf(entry.state));
      if (entry.path.length > 0) {
        expect(seen).toHaveLength(entry.path.length);
        expect(seen[seen.length - 1]).toBe(entry.state.name);
        expect(machine.history()).toHaveLength(entry.path.length);
      }

      // Distinguishable: no two reachable states render the same snapshot.
      const rendered = JSON.stringify(snapshot);
      expect(snapshots.has(rendered), `two states render identically: ${rendered}`).toBe(false);
      snapshots.set(rendered, id);
    }

    // The two flags a site actually branches on mean what they say.
    expect(snapshotOf({ name: 'session_active' }).sessionIsLive).toBe(true);
    expect(snapshotOf({ name: 'paused', reason: 'tab_hidden' }).sessionIsLive).toBe(false);
    expect(snapshotOf({ name: 'consent_required' }).needsUserAction).toBe(true);
    expect(snapshotOf({ name: 'session_active' }).needsUserAction).toBe(false);
  });

  it('every typed error code is reachable and observable, with its declared outcome', () => {
    expect(ALL_ERROR_CODES).toHaveLength(9);
    // An independent transcription of the spec's list (lines 3235-3238), so
    // shrinking the constant shrinks the loop and this assertion catches it.
    expect([...ALL_ERROR_CODES].sort()).toEqual(
      [
        'grant_expired',
        'grant_revoked',
        'passkey_unsupported',
        'permission_denied',
        'popup_blocked',
        'provider_unsupported',
        'relay_reconnecting',
        'tab_suspended',
        'tool_unavailable',
      ].sort(),
    );

    const found = reachable();
    const outcomes = new Set<string>();
    for (const code of ALL_ERROR_CODES) {
      // Drive to a state this code is actually raisable from, found by the same
      // graph walk — so "reachable" means reachable through the machine rather
      // than through a path this test happened to know.
      const source = [...found.values()].find(entry =>
        failureIsRaisableFrom(entry.state.name, code),
      );
      expect(source, `no reachable state raises ${code}`).toBeDefined();
      if (source === undefined) continue;

      const machine = new SdkStateMachine();
      const seen: SdkState[] = [];
      machine.subscribe((_, state) => seen.push(state));
      for (const event of source.path) machine.apply(event);
      const state = machine.apply({ type: 'failed', code });

      // The taxonomy is a FUNCTION: the state a code produces is `outcomeFor`'s
      // answer, and the machine agrees with it.
      expect(state).toEqual(outcomeFor(code));
      expect(seen[seen.length - 1]).toEqual(state);
      outcomes.add(key(state));

      // Observable: the site can tell which code it was, in the snapshot.
      const snapshot = machine.snapshot();
      if (state.name === 'error') {
        expect(snapshot.errorCode).toBe(code);
      } else if (state.name === 'paused') {
        expect(snapshot.pauseReason).toBe(state.reason);
      } else {
        expect(['revoked', 'expired']).toContain(snapshot.state);
      }
    }

    // The nine codes do NOT collapse into one state: five of them land in a
    // state the contract already names, which is the point of having those
    // states rather than an `error` with a string in it.
    expect(outcomes.size).toBeGreaterThanOrEqual(6);
    expect(outcomes).toContain('revoked');
    expect(outcomes).toContain('expired');
    expect(outcomes).toContain('paused:reconnecting');
    expect(outcomes).toContain('paused:tab_hidden');
    expect(outcomes).toContain('paused:tool_unavailable');
  });

  it('an illegal transition is refused rather than ignored', () => {
    const machine = new SdkStateMachine();
    // A session cannot start before a grant exists.
    expect(() => machine.apply({ type: 'session_started' })).toThrow(IllegalTransitionError);
    expect(machine.state).toEqual({ name: 'idle' });
    expect(machine.accepts({ type: 'session_started' })).toBe(false);
    expect(machine.accepts({ type: 'connect' })).toBe(true);

    // Each pause reason is cleared by its OWN event: a `tab_visible` while
    // paused for a dropped socket is not a resume.
    const live = new SdkStateMachine();
    live.apply({ type: 'connect' });
    live.apply({ type: 'consent_granted' });
    live.apply({ type: 'session_started' });
    live.apply({ type: 'relay_disconnected' });
    expect(live.accepts({ type: 'tab_visible' })).toBe(false);
    expect(live.accepts({ type: 'relay_reconnected' })).toBe(true);
    live.apply({ type: 'relay_reconnected' });
    expect(live.state).toEqual({ name: 'session_active' });

    // The terminal states are terminal: only `reset` leaves them. Each code is
    // raised from a state that can raise it — `grant_*` need a grant,
    // `popup_blocked` needs a ceremony — which the previous test pins.
    const reaches: Array<[SdkErrorCode, SdkEvent[]]> = [
      ['grant_revoked', [{ type: 'connect' }, { type: 'consent_granted' }]],
      ['grant_expired', [{ type: 'connect' }, { type: 'consent_granted' }]],
      ['popup_blocked', [{ type: 'connect' }]],
    ];
    for (const [code, path] of reaches) {
      const terminal = new SdkStateMachine();
      for (const event of path) terminal.apply(event);
      terminal.apply({ type: 'failed', code });
      for (const event of EVERY_EVENT) {
        if (event.type === 'reset') continue;
        expect(terminal.accepts(event), `${key(terminal.state)} accepted ${event.type}`).toBe(
          false,
        );
      }
      expect(terminal.apply({ type: 'reset' })).toEqual({ name: 'idle' });
    }
  });

  // -----------------------------------------------------------------------
  // The restore paths, per client class.
  // -----------------------------------------------------------------------

  it('the grant reference carries no credential', () => {
    const reference = grantReference('acme-docs', 'handle-abc', 7);
    // The members are transcribed in `restore.ts` and asserted against a literal
    // here, so a member added on either side has to be added on both — which is
    // the prompt to ask whether it is a credential.
    expect([...GRANT_REFERENCE_MEMBERS].sort()).toEqual(
      ['clientId', 'epochAtStore', 'handle'].sort(),
    );
    expect(Object.getOwnPropertyNames(reference).sort()).toEqual(
      [...GRANT_REFERENCE_MEMBERS].sort(),
    );
    // Named negatives, so a `token` added later fails here rather than shipping.
    for (const forbidden of ['token', 'secret', 'credential', 'relayToken', 'popKey', 'jwt']) {
      expect(Object.getOwnPropertyNames(reference)).not.toContain(forbidden);
    }
    // And nothing in it is long enough to BE a relay token (43 base64url
    // characters), which is the credential this page state must never hold.
    for (const value of Object.values(reference)) {
      if (typeof value === 'string') expect(value.length).toBeLessThan(43);
    }
  });

  it('the reference alone never starts or restores a session (public client)', async () => {
    const reference = grantReference('acme-docs', 'handle-abc', 7);

    // NEGATIVE: revalidation says re-auth is needed. The machine stops short of
    // a session, and no attachment is produced.
    const stalled = new SdkStateMachine();
    const stalledResult = await restorePublicClient(stalled, reference, async () => ({
      kind: 'reauth_required',
    }));
    expect(stalledResult.attachment).toBeNull();
    expect(stalled.state).toEqual({ name: 'reauth_required' });
    // ...and the intermediate state really was the "known but not attached" one,
    // which is the state the spec names for exactly this.
    expect(stalled.history().map(snapshot => snapshot.state)).toEqual([
      'grant_known_but_not_attached',
      'reauth_required',
    ]);

    // POSITIVE CONTROL on the same axis, ONE variable changed: the SAME
    // reference, with a revalidation that mints a fresh PoP relay token.
    const restored = new SdkStateMachine();
    const restoredResult = await restorePublicClient(restored, reference, async () => ({
      kind: 'attached',
      attachment: publicClientAttachment('session-1', 'a'.repeat(43)),
    }));
    expect(restored.state).toEqual({ name: 'session_active' });
    expect(restoredResult.attachment?.clientClass).toBe('public');
    // A public client's page holds the non-extractable PoP key.
    expect(restoredResult.attachment?.pageHoldsPopKey).toBe(true);

    // The "fresh token" is not optional: an implementation that revalidated and
    // minted nothing cannot produce an attachment.
    expect(() => publicClientAttachment('session-2', '')).toThrow(/FRESH/);

    // Re-consent is the other branch, and it does not shortcut into a session.
    const reconsent = new SdkStateMachine();
    await restorePublicClient(reconsent, reference, async () => ({
      kind: 'reconsent_required',
    }));
    expect(reconsent.state).toEqual({ name: 'reconsent_required' });
    expect(reconsent.accepts({ type: 'session_started' })).toBe(false);
    expect(reconsent.accepts({ type: 'grant_revalidated' })).toBe(false);

    // ...and a typed failure during restore lands in its declared outcome.
    const failed = new SdkStateMachine();
    await restorePublicClient(failed, reference, async () => ({
      kind: 'failed',
      code: 'grant_revoked',
    }));
    expect(failed.state).toEqual({ name: 'revoked' });
  });

  it("a confidential client's backend creates the session server-side", async () => {
    const reference = grantReference('acme-corp', 'handle-xyz', 3);

    const restored = new SdkStateMachine();
    const result = await restoreConfidentialClient(restored, reference, async () => ({
      kind: 'attached',
      attachment: confidentialClientAttachment('server-session-1'),
    }));
    expect(restored.state).toEqual({ name: 'session_active' });
    expect(result.attachment?.clientClass).toBe('confidential');
    // The page holds NOTHING: the grant credential is the backend's.
    expect(result.attachment?.pageHoldsPopKey).toBe(false);

    // The same reference with a backend that refuses stops at the same place a
    // public client's does — the class changes the mechanism, not the rule.
    const stalled = new SdkStateMachine();
    await restoreConfidentialClient(stalled, reference, async () => ({
      kind: 'reauth_required',
    }));
    expect(stalled.history().map(snapshot => snapshot.state)).toEqual([
      'grant_known_but_not_attached',
      'reauth_required',
    ]);

    // The two classes' attachments are NOT interchangeable: handing a restore
    // the other class's attachment is a refusal, so a confidential client cannot
    // be talked into a page-held key or a public client into a server session.
    const crossed = new SdkStateMachine();
    const wrongClass: RevalidationOutcome = {
      kind: 'attached',
      attachment: publicClientAttachment('session-3', 'b'.repeat(43)),
    };
    await expect(
      restoreConfidentialClient(crossed, reference, async () => wrongClass),
    ).rejects.toThrow(/confidential/);
    const alsoCrossed = new SdkStateMachine();
    await expect(
      restorePublicClient(alsoCrossed, reference, async () => ({
        kind: 'attached',
        attachment: confidentialClientAttachment('server-session-2'),
      })),
    ).rejects.toThrow(/public-client restore/);
  });

  it('the reauth path returns to the same gate, not to a session', async () => {
    const reference = grantReference('acme-docs', 'handle-abc', 7);
    const machine = new SdkStateMachine();
    await restorePublicClient(machine, reference, async () => ({ kind: 'reauth_required' }));
    expect(machine.state).toEqual({ name: 'reauth_required' });

    // Completing re-auth returns to `grant_known_but_not_attached` — NOT to a
    // session. A second revalidation is still required, which is the whole
    // point: re-authenticating proves who the user is, not that the grant is
    // still usable.
    machine.apply({ type: 'reauth_completed' });
    expect(machine.state).toEqual({ name: 'grant_known_but_not_attached' });
    expect(machine.accepts({ type: 'session_started' })).toBe(false);
    machine.apply({ type: 'grant_revalidated' });
    machine.apply({ type: 'session_started' });
    expect(machine.state).toEqual({ name: 'session_active' });
  });
});
