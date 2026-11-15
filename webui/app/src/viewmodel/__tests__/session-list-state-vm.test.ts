/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ12 (specs/WebUI-Task-Details-Page.md): the sessions sidebar keeps its
 * last good list when a refresh fails, and says the list is stale.
 *
 * The operator pressed Next many times and the sidebar "got empty (it
 * displayed the single current session perhaps)". The route's list reads used
 * `catch { return null }`, so any failed read (429, a step-up challenge, a
 * network error) replaced the list with nothing. These tests drive the state
 * machine with every response kind and assert that items survive each failure.
 *
 * No mocks: the state machine is pure and `SingleFlight` is driven with real
 * promises that the test resolves by hand.
 */

import { describe, expect, it } from 'vitest';
import { ApiClientError } from '@agent-harbor/rest-client';

import {
  applyFailure,
  applySuccess,
  classifyListFailure,
  initialListState,
  pinFocused,
  SingleFlight,
  staleMessage,
  startRefresh,
} from '../session-list-state-vm';

const session = (id: string) => ({ id, title: `session ${id}` });

describe('session list state (TDP-AREQ12)', () => {
  it('tdp_areq12_failed_list_read_keeps_last_good_items', () => {
    let state = applySuccess(initialListState<ReturnType<typeof session>>(), [
      session('a'),
      session('b'),
      session('c'),
    ]);
    expect(state.status.kind).toBe('fresh');

    for (const error of [
      new ApiClientError('too many requests', 429),
      new ApiClientError('unauthorized', 401),
      new ApiClientError('forbidden', 403),
      new ApiClientError('step up', 403, {
        type: 'https://docs.example.com/errors/step-up',
        title: 'Confirm it is you',
        status: 403,
        errors: { stepUpMethods: ['history-passphrase'] },
      } as never),
      new TypeError('Failed to fetch'),
    ]) {
      state = applyFailure(startRefresh(state), error);
      // The regression: the old code returned null here and the list emptied.
      expect(state.items.map(item => item.id)).toEqual(['a', 'b', 'c']);
      expect(state.status.kind).toBe('stale');
    }
  });

  it('tdp_areq12_only_a_successful_empty_response_renders_empty', () => {
    const loaded = applySuccess(initialListState<ReturnType<typeof session>>(), [session('a')]);
    const emptied = applySuccess(loaded, []);
    expect(emptied.items).toEqual([]);
    expect(emptied.status.kind).toBe('fresh');
    expect(emptied.hasLoaded).toBe(true);
  });

  it('tdp_areq12_failure_before_any_success_is_stale_not_empty_fresh', () => {
    const state = applyFailure(
      startRefresh(initialListState<ReturnType<typeof session>>()),
      new ApiClientError('too many requests', 429),
    );
    expect(state.items).toEqual([]);
    expect(state.hasLoaded).toBe(false);
    expect(state.status).toMatchObject({ kind: 'stale', reason: 'rate_limited' });
  });

  it('tdp_areq12_a_later_success_replaces_items_and_clears_stale', () => {
    let state = applySuccess(initialListState<ReturnType<typeof session>>(), [session('a')]);
    state = applyFailure(startRefresh(state), new ApiClientError('x', 429));
    state = applySuccess(startRefresh(state), [session('a'), session('b')]);
    expect(state.items.map(item => item.id)).toEqual(['a', 'b']);
    expect(state.status.kind).toBe('fresh');
  });

  it('tdp_areq12_failures_are_classified_by_reason', () => {
    expect(classifyListFailure(new ApiClientError('x', 429))).toBe('rate_limited');
    expect(classifyListFailure(new ApiClientError('x', 401))).toBe('unauthorized');
    expect(classifyListFailure(new ApiClientError('x', 403))).toBe('forbidden');
    expect(
      classifyListFailure(
        new ApiClientError('x', 403, { errors: { stepUpMethods: ['passkey'] } } as never),
      ),
    ).toBe('step_up');
    expect(classifyListFailure(new TypeError('Failed to fetch'))).toBe('network');
    expect(classifyListFailure(new ApiClientError('x', 500))).toBe('server');
    expect(classifyListFailure('weird')).toBe('unknown');
  });

  it('tdp_areq12_the_focused_session_is_always_in_the_list', () => {
    const empty = pinFocused<ReturnType<typeof session>>([], 'x', id => session(id));
    expect(empty.items.map(item => item.id)).toEqual(['x']);
    expect(empty.pinnedId).toBe('x');

    const present = pinFocused([session('a'), session('x')], 'x', id => session(id));
    expect(present.items.map(item => item.id)).toEqual(['a', 'x']);
    expect(present.pinnedId).toBeNull();

    const noFocus = pinFocused([session('a')], undefined, id => session(id));
    expect(noFocus.items.map(item => item.id)).toEqual(['a']);
  });
});

describe('SingleFlight (TDP-AREQ12: rapid Next never stacks list reads)', () => {
  it('tdp_areq12_rapid_requests_coalesce_into_one_trailing_read', async () => {
    const gates: Array<() => void> = [];
    let started = 0;
    const flight = new SingleFlight(
      () =>
        new Promise<void>(resolve => {
          started += 1;
          gates.push(resolve);
        }),
    );

    const first = flight.request();
    flight.request();
    flight.request();
    flight.request();
    expect(started).toBe(1); // only one read at a time

    gates[0]!();
    await first;
    // One trailing read stands in for the three that arrived meanwhile.
    await Promise.resolve();
    expect(started).toBe(2);
    gates[1]!();
    await flight.idle();
    expect(started).toBe(2);
  });

  it('tdp_areq12_a_failing_read_does_not_block_the_next_request', async () => {
    let calls = 0;
    const flight = new SingleFlight(async () => {
      calls += 1;
      if (calls === 1) throw new Error('boom');
    });
    await flight.request().catch(() => undefined);
    await flight.request();
    expect(calls).toBe(2);
  });
});

describe("the stale-list sentence names the server's own reason", () => {
  const problem = (detail: unknown) =>
    new ApiClientError('unavailable', 503, {
      type: 'https://docs.example.com/errors/history-unavailable',
      title: 'History Unavailable',
      status: 503,
      detail,
    } as never);

  it('a 5xx with a problem detail shows the detail, then the stale note', () => {
    const message = staleMessage(
      'server',
      problem('the Keychain could not ask; run `ah chat-history status`'),
    );
    expect(message).toBe(
      'The server says: the Keychain could not ask; run `ah chat-history status` Showing the last list.',
    );
  });

  it('a 5xx without a usable detail keeps the generic sentence', () => {
    const generic = 'The server did not answer. Showing the last list.';
    expect(staleMessage('server', new ApiClientError('boom', 502))).toBe(generic);
    expect(staleMessage('server', problem('   '))).toBe(generic);
    expect(staleMessage('server', problem(42))).toBe(generic);
    expect(staleMessage('server')).toBe(generic);
  });

  it('control characters are dropped and a long detail is cut', () => {
    const message = staleMessage('server', problem('a\u001b[31mb\nc' + 'x'.repeat(2000)));
    expect(message.startsWith('The server says: a [31mb c' + 'x'.repeat(10))).toBe(true);
    // eslint-disable-next-line no-control-regex
    expect(message).not.toMatch(/[\u0000-\u001f]/);
    expect(message.length).toBeLessThan(700);
    expect(message.endsWith('Showing the last list.')).toBe(true);
  });

  it('other reasons ignore the error', () => {
    expect(staleMessage('network', problem('x'))).toBe('Offline. Showing the last list.');
  });
});
