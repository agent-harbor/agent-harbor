/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The simulated network wrapper of WTA-AREQ12
 * (specs/WebUI-Testing-Architecture.md).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  NETWORK_PROFILES,
  SimulatedNetworkError,
  createNetworkSelection,
  currentNetworkProfile,
  estimateSize,
  resolveNetworkProfile,
  networkProfileId,
  setNetworkProfile,
  storyNetworkDefault,
  streamOf,
  withNetwork,
  type NetworkProfile,
} from '../stand-in-network';

/** 100 ms latency, 8 kbps = 1 byte per millisecond, no jitter. */
const SLOW: NetworkProfile = { name: 'Test', latencyMs: 100, bandwidthKbps: 8 };

/** Track when a promise settles under fake timers. */
function track<T>(promise: Promise<T>) {
  const state: { settled: boolean; value?: T; error?: unknown } = { settled: false };
  promise.then(
    value => Object.assign(state, { settled: true, value }),
    (error: unknown) => Object.assign(state, { settled: true, error }),
  );
  return state;
}

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
  setNetworkProfile(NETWORK_PROFILES.instant);
});

describe('profiles', () => {
  it('resolves ids, names and custom objects', () => {
    expect(resolveNetworkProfile('slow-3g')).toBe(NETWORK_PROFILES['slow-3g']);
    expect(resolveNetworkProfile('Slow 3G')).toBe(NETWORK_PROFILES['slow-3g']);
    expect(resolveNetworkProfile('4G')).toBe(NETWORK_PROFILES['4g']);
    expect(resolveNetworkProfile({ latencyMs: 5, bandwidthKbps: 10 })).toMatchObject({
      name: 'Custom',
      latencyMs: 5,
    });
    expect(resolveNetworkProfile('nope')).toBeUndefined();
    expect(resolveNetworkProfile(undefined)).toBeUndefined();
  });

  it('defaults to Instant and is settable', () => {
    expect(currentNetworkProfile()).toBe(NETWORK_PROFILES.instant);
    setNetworkProfile(SLOW);
    expect(currentNetworkProfile()).toBe(SLOW);
  });

  it('estimates size from JSON and tolerates non-serialisable values', () => {
    expect(estimateSize({ a: 1 })).toBe(7);
    expect(estimateSize(undefined)).toBe(0);
    const circular: Record<string, unknown> = {};
    circular['self'] = circular;
    expect(estimateSize(circular)).toBe(0);
    expect(estimateSize(10n)).toBe(0);
  });
});

describe('story default profile', () => {
  it('reads parameters.network.default as an id or a name', () => {
    expect(storyNetworkDefault({ network: { default: 'slow-3g' } })).toBe('slow-3g');
    expect(storyNetworkDefault({ network: { default: 'Slow 3G' } })).toBe('slow-3g');
    expect(storyNetworkDefault({ network: { default: 'nope' } })).toBeUndefined();
    expect(storyNetworkDefault({ network: 'slow-3g' })).toBeUndefined();
    expect(storyNetworkDefault({})).toBeUndefined();
    expect(storyNetworkDefault(undefined)).toBeUndefined();
    expect(networkProfileId('4G')).toBe('4g');
  });

  it('wta_areq12_story_default_shows_on_arrival_and_the_toolbar_can_switch_it', () => {
    const select = createNetworkSelection('instant');
    // Arrival: the story's default applies and the toolbar is set to show it.
    expect(select({ storyId: 'a', selected: 'instant', storyDefault: 'slow-3g' })).toEqual({
      profileId: 'slow-3g',
      update: 'slow-3g',
    });
    // A render before the toolbar reports the update keeps the default.
    expect(select({ storyId: 'a', selected: 'instant', storyDefault: 'slow-3g' })).toEqual({
      profileId: 'slow-3g',
    });
    expect(select({ storyId: 'a', selected: 'slow-3g', storyDefault: 'slow-3g' })).toEqual({
      profileId: 'slow-3g',
    });
    // The operator switches: the switch applies to the current viewing.
    expect(select({ storyId: 'a', selected: '4g', storyDefault: 'slow-3g' })).toEqual({
      profileId: '4g',
    });
    expect(select({ storyId: 'a', selected: '4g', storyDefault: 'slow-3g' })).toEqual({
      profileId: '4g',
    });
  });

  it('wta_areq12_navigating_applies_the_next_story_default', () => {
    const select = createNetworkSelection('instant');
    select({ storyId: 'a', selected: 'instant', storyDefault: 'slow-3g' });
    select({ storyId: 'a', selected: 'slow-3g', storyDefault: 'slow-3g' });
    select({ storyId: 'a', selected: 'lan', storyDefault: 'slow-3g' });
    expect(select({ storyId: 'b', selected: 'lan', storyDefault: '4g' })).toEqual({
      profileId: '4g',
      update: '4g',
    });
    // A story without a default returns to the operator's own choice, not to
    // the profile the previous story declared or the switch made on it.
    select({ storyId: 'b', selected: '4g', storyDefault: '4g' });
    expect(select({ storyId: 'c', selected: '4g', storyDefault: undefined })).toEqual({
      profileId: 'instant',
      update: 'instant',
    });
  });

  it('keeps the operator choice across stories without a default', () => {
    const select = createNetworkSelection('instant');
    expect(select({ storyId: 'c', selected: 'instant', storyDefault: undefined })).toEqual({
      profileId: 'instant',
    });
    expect(select({ storyId: 'c', selected: 'broadband', storyDefault: undefined })).toEqual({
      profileId: 'broadband',
    });
    expect(select({ storyId: 'd', selected: 'broadband', storyDefault: undefined })).toEqual({
      profileId: 'broadband',
    });
    select({ storyId: 'a', selected: 'broadband', storyDefault: 'slow-3g' });
    select({ storyId: 'a', selected: 'slow-3g', storyDefault: 'slow-3g' });
    expect(select({ storyId: 'd', selected: 'slow-3g', storyDefault: undefined })).toEqual({
      profileId: 'broadband',
      update: 'broadband',
    });
  });

  it('an explicit URL profile is not replaced by the first story default', () => {
    const select = createNetworkSelection('instant');
    expect(
      select({ storyId: 'a', selected: '4g', storyDefault: 'slow-3g', explicitInUrl: true }),
    ).toEqual({ profileId: '4g' });
    expect(
      select({ storyId: 'b', selected: '4g', storyDefault: 'lan', explicitInUrl: true }),
    ).toEqual({ profileId: 'lan', update: 'lan' });
  });
});

describe('withNetwork on promises', () => {
  it('wta_areq12_delays_by_latency_plus_size_over_bandwidth', async () => {
    const payload = 'x'.repeat(48); // JSON: 50 bytes -> 50 ms at 1 byte/ms
    const services = withNetwork({ load: async () => payload }, () => SLOW);
    const state = track(services.load());
    await vi.advanceTimersByTimeAsync(149);
    expect(state.settled).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(state).toMatchObject({ settled: true, value: payload });
  });

  it('wta_areq12_adds_jitter_from_the_random_source', async () => {
    const services = withNetwork(
      { load: () => Promise.resolve(null) }, // "null": 4 bytes
      () => ({ ...SLOW, jitterMs: 40 }),
      { random: () => 0.5 },
    );
    const state = track(services.load());
    await vi.advanceTimersByTimeAsync(123);
    expect(state.settled).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(state.settled).toBe(true);
  });

  it('wta_areq12_fails_at_the_failure_rate', async () => {
    const services = withNetwork({ load: async () => 1 }, () => ({ ...SLOW, failureRate: 0.3 }), {
      random: () => 0.1,
    });
    const state = track(services.load());
    await vi.advanceTimersByTimeAsync(100);
    expect(state.error).toBeInstanceOf(SimulatedNetworkError);
  });

  it('wta_areq12_reads_the_profile_at_each_call', async () => {
    const services = withNetwork({ load: async () => 1 });
    const instant = track(services.load());
    await vi.advanceTimersByTimeAsync(0);
    expect(instant.settled).toBe(true);
    setNetworkProfile(SLOW);
    const slow = track(services.load());
    await vi.advanceTimersByTimeAsync(50);
    expect(slow.settled).toBe(false);
    await vi.advanceTimersByTimeAsync(51);
    expect(slow.settled).toBe(true);
  });

  it('wta_areq12_instant_returns_the_stand_in_result_itself', () => {
    const promise = Promise.resolve(1);
    const services = withNetwork({ load: () => promise }, () => NETWORK_PROFILES.instant);
    expect(services.load()).toBe(promise);
  });

  it('wta_areq12_wraps_nested_services_and_passes_sync_calls_and_accessors_through', async () => {
    let count = 0;
    const raw = {
      api: {
        prefix: 'p',
        get: async function (this: { prefix: string }, id: string) {
          return `${this.prefix}:${id}`;
        },
      },
      count: () => count,
      increment() {
        count += 1;
        return count;
      },
      items: [1, 2, 3],
    };
    const services = withNetwork(raw, () => SLOW);
    expect(services.increment()).toBe(1);
    expect(services.count()).toBe(1);
    expect(services.items).toBe(raw.items);
    expect(services.api.prefix).toBe('p');
    expect(services.api).toBe(services.api);
    expect(services.api.get).toBe(services.api.get);
    const state = track(services.api.get('a'));
    await vi.advanceTimersByTimeAsync(100);
    expect(state.settled).toBe(false);
    await vi.advanceTimersByTimeAsync(10);
    expect(state.value).toBe('p:a');
  });

  it('wta_areq12_aborts_a_pending_delay', async () => {
    const services = withNetwork(
      { load: async (_options: { signal: AbortSignal }) => 1 },
      () => SLOW,
    );
    const controller = new AbortController();
    const state = track(services.load({ signal: controller.signal }));
    await vi.advanceTimersByTimeAsync(10);
    controller.abort();
    await vi.advanceTimersByTimeAsync(0);
    expect(state.error).toBeDefined();
  });
});

describe('withNetwork on streams', () => {
  async function collectTimes<T>(stream: AsyncIterable<T>) {
    const start = Date.now();
    const times: Array<{ at: number; value: T }> = [];
    const done = (async () => {
      for await (const value of stream) times.push({ at: Date.now() - start, value });
    })();
    return { times, done };
  }

  it('wta_areq12_first_chunk_waits_latency_and_later_chunks_their_transfer', async () => {
    // Each chunk ["ab"] is 6 bytes of JSON -> 6 ms at 1 byte/ms.
    const services = withNetwork(
      { tail: () => streamOf(['ab', 'ab', 'ab'], { chunkSize: 1 }) },
      () => SLOW,
    );
    const { times, done } = await collectTimes(services.tail());
    await vi.advanceTimersByTimeAsync(1000);
    await done;
    expect(times.map(t => t.at)).toEqual([106, 112, 118]);
    expect(times.map(t => t.value)).toEqual([['ab'], ['ab'], ['ab']]);
  });

  it('wta_areq12_source_pacing_and_network_combine', async () => {
    const services = withNetwork(
      { tail: () => streamOf([1, 2, 3, 4], { chunkSize: 2, intervalMs: 500 }) },
      () => SLOW,
    );
    const { times, done } = await collectTimes(services.tail());
    await vi.advanceTimersByTimeAsync(2000);
    await done;
    // "[1,2]" = 5 bytes. The source produces the second chunk 500 ms after
    // the first, and it then travels the latency like the first did.
    expect(times.map(t => t.at)).toEqual([105, 605]);
  });

  it('wta_areq12_cancelling_the_wrapped_stream_reaches_the_source', async () => {
    let cancelled = false;
    async function* source() {
      try {
        for (let i = 0; ; i += 1) yield i;
      } finally {
        cancelled = true;
      }
    }
    const services = withNetwork({ tail: () => source() }, () => SLOW);
    const done = (async () => {
      for await (const value of services.tail()) if (value >= 1) break;
    })();
    await vi.advanceTimersByTimeAsync(1000);
    await done;
    expect(cancelled).toBe(true);
  });

  it('wta_areq12_a_failing_stream_rejects_after_latency', async () => {
    const services = withNetwork(
      { tail: () => streamOf([1]) },
      () => ({ ...SLOW, failureRate: 1 }),
      { random: () => 0 },
    );
    const iterator = services.tail()[Symbol.asyncIterator]();
    const state = track(iterator.next());
    await vi.advanceTimersByTimeAsync(99);
    expect(state.settled).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(state.error).toBeInstanceOf(SimulatedNetworkError);
  });

  it('wta_areq12_wraps_readable_streams_and_propagates_cancel', async () => {
    let cancelled = false;
    let pulled = 0;
    const services = withNetwork(
      {
        tail: () =>
          new ReadableStream<string>({
            pull(controller) {
              pulled += 1;
              controller.enqueue('abcd'); // 6 bytes of JSON
            },
            cancel() {
              cancelled = true;
            },
          }),
      },
      () => SLOW,
    );
    const stream = services.tail();
    expect(stream).toBeInstanceOf(ReadableStream);
    const reader = stream.getReader();
    const first = track(reader.read());
    await vi.advanceTimersByTimeAsync(105);
    expect(first.settled).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(first.value).toEqual({ done: false, value: 'abcd' });
    expect(pulled).toBeGreaterThan(0);
    await reader.cancel();
    await vi.advanceTimersByTimeAsync(0);
    expect(cancelled).toBe(true);
  });
});

describe('streamOf', () => {
  it('chunks a fixture array', async () => {
    const chunks: number[][] = [];
    for await (const chunk of streamOf([1, 2, 3, 4, 5], { chunkSize: 2 })) chunks.push(chunk);
    expect(chunks).toEqual([[1, 2], [3, 4], [5]]);
  });
});
