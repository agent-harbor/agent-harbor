/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ12 and TDP-AREQ14: the sessions sidebar's store survives failed reads
 * and rapid refreshes. This is the regression for the operator's "sidebar empty
 * after many Next": a read refused with 429 (or a step-up challenge) used to
 * replace the list with nothing.
 *
 * No mocks beyond the injected `read`, which stands in for the daemon and is
 * driven by promises the test resolves by hand.
 */

import { describe, expect, it } from 'vitest';
import { ApiClientError } from '@agent-harbor/rest-client';

import { createSessionListStore, type ListReadResult } from '../session-list-store';

interface Row {
  id: string;
}
const rows = (...ids: string[]): ListReadResult<Row> => ({
  ok: true,
  items: ids.map(id => ({ id })),
});

describe('session list store', () => {
  it('tdp_areq12_rapid_next_with_refused_reads_never_empties_the_list', async () => {
    let call = 0;
    const store = createSessionListStore<Row>(async () => {
      call += 1;
      // The first read works; every later one is refused, as under rapid Next.
      return call === 1 ? rows('a', 'b', 'c') : { ok: false, error: new ApiClientError('x', 429) };
    });

    await store.refresh({});
    expect(store.state().items).toHaveLength(3);

    for (let press = 0; press < 50; press++) {
      void store.refresh({ q: String(press) });
      expect(store.state().items.length).toBeGreaterThan(0); // never empty, mid-flight too
    }
    const idle = store.refresh({});
    await idle;
    expect(store.state().items.map(row => row.id)).toEqual(['a', 'b', 'c']);
    expect(store.state().status).toMatchObject({ kind: 'stale', reason: 'rate_limited' });
  });

  it('tdp_areq12_a_throwing_read_is_a_failed_read_not_an_empty_list', async () => {
    let call = 0;
    const store = createSessionListStore<Row>(async () => {
      call += 1;
      if (call === 1) return rows('a');
      throw new TypeError('Failed to fetch');
    });
    await store.refresh({});
    await store.refresh({});
    expect(store.state().items).toEqual([{ id: 'a' }]);
    expect(store.state().status).toMatchObject({ kind: 'stale', reason: 'network' });
  });

  it('tdp_areq12_requests_during_a_read_share_one_trailing_read_with_the_latest_params', async () => {
    const seen: Array<Record<string, string>> = [];
    const gates: Array<() => void> = [];
    const store = createSessionListStore<Row>(
      params =>
        new Promise(resolve => {
          seen.push(params);
          gates.push(() => resolve(rows(params['q'] ?? 'none')));
        }),
    );

    const first = store.refresh({ q: '1' });
    void store.refresh({ q: '2' });
    void store.refresh({ q: '3' });
    const last = store.refresh({ q: '4' });
    expect(seen).toEqual([{ q: '1' }]);

    gates[0]!();
    await first;
    await Promise.resolve();
    gates[1]!();
    await last;
    // Two reads in all, and the second used the latest parameters.
    expect(seen).toEqual([{ q: '1' }, { q: '4' }]);
    expect(store.state().items).toEqual([{ id: '4' }]);
    expect(store.state().status.kind).toBe('fresh');
  });

  it('tdp_areq14_the_list_is_there_for_the_next_page_to_paint_before_its_own_read', async () => {
    const store = createSessionListStore<Row>(async () => rows('a', 'b'));
    await store.refresh({});
    // A second page mount sees the items at once, before any new read.
    expect(store.state().items.map(row => row.id)).toEqual(['a', 'b']);
    expect(store.state().hasLoaded).toBe(true);
  });

  it('plb_history_budget_a_list_read_a_minute_ago_with_the_same_query_is_not_read_again', async () => {
    let clock = 1_000;
    let reads = 0;
    const store = createSessionListStore<Row>(
      async () => {
        reads += 1;
        return rows('a', 'b');
      },
      () => clock,
    );
    await store.refresh({ limit: '100' }, { maxAgeMs: 60_000 });
    clock += 30_000;
    // Next, Prev, a page shown again: nothing is requested.
    await store.refresh({ limit: '100' }, { maxAgeMs: 60_000 });
    await store.refresh({ limit: '100' }, { maxAgeMs: 60_000 });
    expect(reads).toBe(1);
    // A different query, an expired list and a forced refresh (Retry) all read.
    await store.refresh({ limit: '100', q: 'x' }, { maxAgeMs: 60_000 });
    expect(reads).toBe(2);
    clock += 61_000;
    await store.refresh({ limit: '100', q: 'x' }, { maxAgeMs: 60_000 });
    expect(reads).toBe(3);
    await store.refresh({ limit: '100', q: 'x' });
    expect(reads).toBe(4);
  });

  it('plb_history_budget_a_failed_read_is_never_fresh_so_a_refused_list_is_retried', async () => {
    let reads = 0;
    const store = createSessionListStore<Row>(async () => {
      reads += 1;
      return reads === 1 ? { ok: false, error: new ApiClientError('x', 429) } : rows('a');
    });
    await store.refresh({}, { maxAgeMs: 60_000 });
    await store.refresh({}, { maxAgeMs: 60_000 });
    expect(reads).toBe(2);
    expect(store.state().items).toHaveLength(1);
  });
});
