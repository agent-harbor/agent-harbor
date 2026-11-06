/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PLB-AREQ10: an idle page sends few requests. These run the real poll on fake
 * timers, so 30 s of idle time is simulated in milliseconds; the source answers
 * immediately, as an idle list endpoint does.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  isEndpointMissing,
  nextPollDelay,
  startBackedOffPoll,
  type BackedOffPoll,
  type PollOutcome,
} from '../backed-off-poll';

const OPTIONS = { activeMs: 2_000, idleMs: 15_000, hiddenMs: 30_000 };

let running: BackedOffPoll | undefined;

beforeEach(() => {
  vi.useFakeTimers();
});

afterEach(() => {
  running?.stop();
  running = undefined;
  vi.useRealTimers();
});

/** A source whose every answer is `outcome`, counting how often it was asked. */
function source(outcome: () => PollOutcome, hidden = () => false) {
  const poll = vi.fn(async (): Promise<PollOutcome> => outcome());
  running = startBackedOffPoll({ ...OPTIONS, poll, isHidden: hidden });
  return poll;
}

describe('backed-off poll (PLB-AREQ10)', () => {
  it('plb_areq10_an_idle_source_is_polled_four_times_in_thirty_seconds', async () => {
    const poll = source(() => 'quiet');
    await vi.advanceTimersByTimeAsync(30_000);
    // The first read is at 0 s; each later delay doubles from the 2 s active delay
    // (4 s, 8 s), then reaches the 15 s ceiling: reads at 0, 4, 12 and 27 s.
    expect(poll.mock.calls.length).toBe(4);
  });

  it('plb_areq10_a_visible_tab_coming_back_polls_at_once', async () => {
    let hidden = true;
    const poll = vi.fn(async (): Promise<PollOutcome> => 'quiet');
    running = startBackedOffPoll({ ...OPTIONS, poll, isHidden: () => hidden });
    await vi.advanceTimersByTimeAsync(10_000);
    const before = poll.mock.calls.length;
    hidden = false;
    document.dispatchEvent(new Event('visibilitychange'));
    await vi.advanceTimersByTimeAsync(0);
    expect(poll.mock.calls.length).toBe(before + 1);
  });

  it('plb_areq10_a_poll_asked_for_during_a_read_does_not_overlap_it', async () => {
    let finish!: () => void;
    let inFlight = 0;
    let maxInFlight = 0;
    const poll = vi.fn(
      () =>
        new Promise<PollOutcome>(resolve => {
          inFlight += 1;
          maxInFlight = Math.max(maxInFlight, inFlight);
          finish = () => {
            inFlight -= 1;
            resolve('quiet');
          };
        }),
    );
    running = startBackedOffPoll({ ...OPTIONS, poll, isHidden: () => false });
    running.pollNow();
    running.pollNow();
    expect(poll.mock.calls.length).toBe(1);
    finish();
    await vi.advanceTimersByTimeAsync(0);
    expect(maxInFlight).toBe(1);
  });

  it('plb_areq10_a_busy_source_keeps_the_active_cadence', async () => {
    const poll = source(() => 'busy');
    await vi.advanceTimersByTimeAsync(30_000);
    // One poll at once, then every 2 s: 16 in 30 s.
    expect(poll.mock.calls.length).toBe(16);
  });

  it('plb_areq10_a_hidden_document_polls_at_the_hidden_interval', async () => {
    const poll = source(
      () => 'busy',
      () => true,
    );
    await vi.advanceTimersByTimeAsync(29_000);
    expect(poll.mock.calls.length).toBe(1);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(poll.mock.calls.length).toBe(2);
  });

  it('plb_areq10_pollnow_restarts_the_cadence_from_the_active_delay', async () => {
    const poll = source(() => 'quiet');
    await vi.advanceTimersByTimeAsync(20_000);
    const before = poll.mock.calls.length;
    running!.pollNow();
    await vi.advanceTimersByTimeAsync(0);
    expect(poll.mock.calls.length).toBe(before + 1);
  });

  it('plb_areq10_a_failing_poll_backs_off_and_the_next_poll_still_runs', async () => {
    const poll = vi.fn(async (): Promise<PollOutcome> => {
      throw new Error('list endpoint down');
    });
    running = startBackedOffPoll({ ...OPTIONS, poll, isHidden: () => false });
    await vi.advanceTimersByTimeAsync(30_000);
    expect(poll.mock.calls.length).toBeGreaterThan(1);
    expect(poll.mock.calls.length).toBeLessThanOrEqual(6);
  });

  it('plb_areq10_stop_ends_the_polling', async () => {
    const poll = source(() => 'busy');
    running!.stop();
    await vi.advanceTimersByTimeAsync(30_000);
    expect(poll.mock.calls.length).toBe(1);
  });

  it('plb_areq10_the_delay_policy_doubles_when_quiet_and_resets_when_busy', () => {
    expect(nextPollDelay(OPTIONS, 2_000, 'quiet', false)).toBe(4_000);
    expect(nextPollDelay(OPTIONS, 8_000, 'quiet', false)).toBe(15_000);
    expect(nextPollDelay(OPTIONS, 15_000, 'quiet', false)).toBe(15_000);
    expect(nextPollDelay(OPTIONS, 15_000, 'busy', false)).toBe(2_000);
    expect(nextPollDelay(OPTIONS, 2_000, 'busy', true)).toBe(30_000);
  });
});

describe('a source that answers 404 (hub sessions)', () => {
  it('plb_areq10_a_missing_endpoint_is_asked_once_until_the_key_changes', async () => {
    const poll = source(() => 'gone');
    await vi.advanceTimersByTimeAsync(60_000);
    // A hub session's daemon does not relay the list: one request, then silence.
    expect(poll.mock.calls.length).toBe(1);

    // The focused session changed: asked once for the new one.
    running?.pollNow();
    await vi.advanceTimersByTimeAsync(60_000);
    expect(poll.mock.calls.length).toBe(2);
  });
});

describe('isEndpointMissing', () => {
  it('is true for an error carrying HTTP status 404 and for nothing else', () => {
    expect(isEndpointMissing(Object.assign(new Error('x'), { status: 404 }))).toBe(true);
    expect(isEndpointMissing(Object.assign(new Error('x'), { status: 500 }))).toBe(false);
    expect(isEndpointMissing(new Error('network'))).toBe(false);
    expect(isEndpointMissing(null)).toBe(false);
  });
});
