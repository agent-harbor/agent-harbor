/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Simulated network conditions for Storybook stand-in services
 * (specs/WebUI-Testing-Architecture.md, WTA-AREQ12).
 *
 * A stand-in service answers instantly; the product meets a real network.
 * `withNetwork` wraps a page's injected stand-in services so that every
 * asynchronous operation behaves as if it crossed the network described by
 * the selected `NetworkProfile`:
 *
 * - an operation returning a Promise resolves after the latency (plus a
 *   random jitter) and the time its result's JSON size takes over the
 *   bandwidth, or rejects at the profile's failure rate;
 * - an operation returning a stream (an `AsyncIterable` or a `ReadableStream`)
 *   delivers its first chunk after the latency and each chunk after the time
 *   its size takes over the bandwidth; cancelling the wrapped stream cancels
 *   the source;
 * - synchronous operations and reactive accessors pass through unchanged, and
 *   nested service objects (`services.api.x`) are wrapped recursively.
 *
 * The profile is read at each call, so changing the Storybook toolbar's
 * "Network" item (published here by `.storybook/preview.tsx`) applies to the
 * next request without re-creating the services. No stand-in implements
 * delays of its own.
 */

export interface NetworkProfile {
  /** Display name, as the Storybook toolbar shows it. */
  name: string;
  /** One-way delay added before a response (or a stream's first chunk). */
  latencyMs: number;
  /** Throughput in kilobits per second; `Infinity` for unlimited. */
  bandwidthKbps: number;
  /** Up to this many milliseconds are added to the latency, uniformly at random. */
  jitterMs?: number;
  /** Probability in [0, 1] that an operation fails with a simulated network error. */
  failureRate?: number;
}

/**
 * The named profiles. The keys are the values of the Storybook `network`
 * global (URL-safe: `&globals=network:slow-3g`). The 4G and Slow 3G figures
 * follow the Chrome DevTools throttling presets.
 */
export const NETWORK_PROFILES = {
  instant: { name: 'Instant', latencyMs: 0, bandwidthKbps: Number.POSITIVE_INFINITY },
  lan: { name: 'LAN', latencyMs: 2, bandwidthKbps: 100_000, jitterMs: 1 },
  broadband: { name: 'Broadband', latencyMs: 20, bandwidthKbps: 20_000, jitterMs: 5 },
  '4g': { name: '4G', latencyMs: 60, bandwidthKbps: 9_000, jitterMs: 20 },
  'slow-3g': { name: 'Slow 3G', latencyMs: 400, bandwidthKbps: 400, jitterMs: 100 },
} as const satisfies Record<string, NetworkProfile>;

export type NetworkProfileId = keyof typeof NETWORK_PROFILES;

export const DEFAULT_NETWORK_PROFILE_ID: NetworkProfileId = 'instant';

/**
 * Resolve a profile from its id (`slow-3g`) or its name (`Slow 3G`), case
 * insensitively; a `NetworkProfile` object is returned as given. Unknown or
 * missing values give `undefined`.
 */
export function resolveNetworkProfile(value: unknown): NetworkProfile | undefined {
  if (value && typeof value === 'object') {
    const candidate = value as Partial<NetworkProfile>;
    if (typeof candidate.latencyMs === 'number' && typeof candidate.bandwidthKbps === 'number') {
      return { name: 'Custom', ...candidate } as NetworkProfile;
    }
    return undefined;
  }
  if (typeof value !== 'string') return undefined;
  const key = value.trim().toLowerCase();
  for (const [id, profile] of Object.entries(NETWORK_PROFILES)) {
    if (id === key || profile.name.toLowerCase() === key) return profile;
  }
  return undefined;
}

let selectedProfile: NetworkProfile = NETWORK_PROFILES[DEFAULT_NETWORK_PROFILE_ID];

/** The profile selected in Storybook (the toolbar's "Network" global). */
export function currentNetworkProfile(): NetworkProfile {
  return selectedProfile;
}

/** Publish the selected profile. Called by the Storybook decorator, and by tests. */
export function setNetworkProfile(profile: NetworkProfile): void {
  selectedProfile = profile;
}

/** The id of a named profile given by id or name, case insensitively; `undefined` otherwise. */
export function networkProfileId(value: unknown): NetworkProfileId | undefined {
  if (typeof value !== 'string') return undefined;
  const key = value.trim().toLowerCase();
  for (const [id, profile] of Object.entries(NETWORK_PROFILES)) {
    if (id === key || profile.name.toLowerCase() === key) return id as NetworkProfileId;
  }
  return undefined;
}

/**
 * A story's declared default profile: `parameters.network.default`, a profile
 * id or name (`{ network: { default: 'slow-3g' } }` on a story or its meta).
 */
export function storyNetworkDefault(parameters: unknown): NetworkProfileId | undefined {
  const network = (parameters as { network?: unknown } | undefined)?.network;
  if (!network || typeof network !== 'object') return undefined;
  return networkProfileId((network as { default?: unknown }).default);
}

export interface NetworkSelectionInput {
  /** The story being rendered. */
  storyId: string;
  /** The toolbar's current `network` global. */
  selected: unknown;
  /** The story's declared default (`storyNetworkDefault`), if any. */
  storyDefault: NetworkProfileId | undefined;
  /**
   * True when the page was opened with `network` in its URL globals
   * (`&globals=network:4g`): an explicit choice that the first story's
   * default does not replace.
   */
  explicitInUrl?: boolean;
}

export interface NetworkSelectionDecision {
  /** The profile this render runs under. */
  profileId: NetworkProfileId;
  /** Set the toolbar's `network` global to this value, so it shows the profile. */
  update?: NetworkProfileId;
}

/**
 * Which profile applies, as the operator decided for the preview surface:
 * a story's declared profile is the default shown in the toolbar on arrival;
 * the toolbar can switch it for the current viewing; navigating to another
 * story applies that story's own default. A story that declares none runs
 * under the operator's own last choice made on such a story (the project
 * default, Instant, until one is made), so a profile one story declared does
 * not follow the operator to the next.
 *
 * Storybook's story-level `globals` are not used for the default: they lock
 * the toolbar item while the story is shown.
 */
export function createNetworkSelection(
  initial: NetworkProfileId = DEFAULT_NETWORK_PROFILE_ID,
): (input: NetworkSelectionInput) => NetworkSelectionDecision {
  let storyId: string | undefined;
  let declares = false;
  let userChoice: NetworkProfileId = initial;
  let expected: NetworkProfileId = initial;
  let pending = false;

  return input => {
    const selected = networkProfileId(input.selected) ?? initial;
    if (input.storyId !== storyId) {
      const first = storyId === undefined;
      storyId = input.storyId;
      declares = input.storyDefault !== undefined;
      pending = false;
      if (first) {
        // The toolbar's value before any story applied a default.
        if (!(input.explicitInUrl && declares)) userChoice = selected;
        if (input.explicitInUrl) {
          expected = selected;
          return { profileId: selected };
        }
      }
      const target = input.storyDefault ?? userChoice;
      expected = target;
      if (selected === target) return { profileId: target };
      pending = true;
      return { profileId: target, update: target };
    }
    if (pending) {
      // Until the toolbar reports the applied default, keep running under it.
      if (selected !== expected) return { profileId: expected };
      pending = false;
    }
    if (selected !== expected) {
      // The operator switched the toolbar on this story.
      expected = selected;
      if (!declares) userChoice = selected;
    }
    return { profileId: selected };
  };
}

export interface WithNetworkOptions {
  /** Source of randomness for jitter and failures; `Math.random` by default. */
  random?: () => number;
  /** Clock in milliseconds; `Date.now` by default. */
  now?: () => number;
}

/** The error a simulated network failure rejects with. */
export class SimulatedNetworkError extends Error {
  constructor(profile: NetworkProfile, operation: string) {
    super(`Simulated network failure (${profile.name}) in ${operation}`);
    this.name = 'SimulatedNetworkError';
  }
}

function isInstant(profile: NetworkProfile): boolean {
  return (
    profile.latencyMs <= 0 &&
    !(profile.jitterMs && profile.jitterMs > 0) &&
    !(profile.failureRate && profile.failureRate > 0) &&
    !Number.isFinite(profile.bandwidthKbps)
  );
}

/** Approximate wire size in bytes: the length of the value's JSON, 0 if it has none. */
export function estimateSize(value: unknown): number {
  if (value === undefined || typeof value === 'function' || typeof value === 'symbol') return 0;
  try {
    const json = JSON.stringify(value);
    return json === undefined ? 0 : json.length;
  } catch {
    // Circular structures, BigInt, getters that throw: count nothing rather
    // than let the simulation become the failure.
    return 0;
  }
}

/** Milliseconds `bytes` take over the profile's bandwidth. */
export function transferMs(profile: NetworkProfile, bytes: number): number {
  if (!Number.isFinite(profile.bandwidthKbps) || profile.bandwidthKbps <= 0 || bytes <= 0) return 0;
  // kilobits per second = bits per millisecond.
  return (bytes * 8) / profile.bandwidthKbps;
}

function latencyMs(profile: NetworkProfile, random: () => number): number {
  const jitter = profile.jitterMs && profile.jitterMs > 0 ? random() * profile.jitterMs : 0;
  return Math.max(0, profile.latencyMs + jitter);
}

function abortReason(signal: AbortSignal): unknown {
  return signal.reason ?? new DOMException('The operation was aborted.', 'AbortError');
}

function sleep(ms: number, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) return Promise.reject(abortReason(signal));
  if (ms <= 0) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const onAbort = () => {
      clearTimeout(timer);
      reject(abortReason(signal as AbortSignal));
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener('abort', onAbort);
      resolve();
    }, ms);
    signal?.addEventListener('abort', onAbort, { once: true });
  });
}

/** An `AbortSignal` passed to the operation, directly or as `{ signal }`. */
function findSignal(args: unknown[]): AbortSignal | undefined {
  if (typeof AbortSignal === 'undefined') return undefined;
  for (const arg of args) {
    if (arg instanceof AbortSignal) return arg;
    if (arg && typeof arg === 'object') {
      const signal = (arg as { signal?: unknown }).signal;
      if (signal instanceof AbortSignal) return signal;
    }
  }
  return undefined;
}

function isThenable(value: unknown): value is PromiseLike<unknown> {
  return (
    (typeof value === 'object' || typeof value === 'function') &&
    value !== null &&
    typeof (value as { then?: unknown }).then === 'function'
  );
}

function isReadableStream(value: unknown): value is ReadableStream<unknown> {
  return typeof ReadableStream !== 'undefined' && value instanceof ReadableStream;
}

function isAsyncIterable(value: unknown): value is AsyncIterable<unknown> {
  return (
    typeof value === 'object' &&
    value !== null &&
    typeof (value as { [Symbol.asyncIterator]?: unknown })[Symbol.asyncIterator] === 'function'
  );
}

interface Simulation {
  profile: NetworkProfile;
  random: () => number;
  now: () => number;
  operation: string;
  signal: AbortSignal | undefined;
}

function fails(sim: Simulation): boolean {
  const rate = sim.profile.failureRate ?? 0;
  return rate > 0 && sim.random() < rate;
}

async function delayPromise<T>(
  sim: Simulation,
  call: () => PromiseLike<T> | T,
): Promise<Awaited<T>> {
  const latency = latencyMs(sim.profile, sim.random);
  if (fails(sim)) {
    // The response is lost. The stand-in has seen the request, as a server
    // may have before a connection drops; its answer is discarded.
    Promise.resolve(call()).catch(() => undefined);
    await sleep(latency, sim.signal);
    throw new SimulatedNetworkError(sim.profile, sim.operation);
  }
  // The stand-in's own time overlaps the latency, as server time does.
  const [value] = await Promise.all([call(), sleep(latency, sim.signal)]);
  await sleep(transferMs(sim.profile, estimateSize(value)), sim.signal);
  return value;
}

/** Chunks read ahead of the consumer, as a socket buffer holds them. */
const READ_AHEAD_CHUNKS = 16;

type Slot<T> = { arrival: number } & ({ result: IteratorResult<T> } | { error: unknown });

/**
 * Deliver `source` as a network would. The source is read ahead (up to
 * `READ_AHEAD_CHUNKS`), as a server pushes into a connection, and chunk i
 * arrives at `max(producedAt_i + latency, arrival_{i-1}) + size_i / bandwidth`:
 * the first chunk waits the latency, the following ones only their transfer
 * time (plus whatever time the source itself takes to produce them).
 * `return()` on the wrapped iterator stops the read-ahead and calls the
 * source's `return()`.
 */
function delayAsyncIterable<T>(sim: Simulation, source: AsyncIterable<T>): AsyncIterable<T> {
  return {
    [Symbol.asyncIterator](): AsyncIterator<T> {
      const iterator = source[Symbol.asyncIterator]();
      const latency = latencyMs(sim.profile, sim.random);
      const failed = fails(sim);
      const startedAt = sim.now();
      const buffer: Array<Slot<T>> = [];
      let lineFreeAt = 0;
      let pumping = false;
      let closed = false;
      let wakeConsumer: (() => void) | undefined;
      let wakeProducer: (() => void) | undefined;
      const wake = (which: 'consumer' | 'producer') => {
        const fn = which === 'consumer' ? wakeConsumer : wakeProducer;
        if (which === 'consumer') wakeConsumer = undefined;
        else wakeProducer = undefined;
        fn?.();
      };
      const pump = async () => {
        try {
          while (!closed) {
            if (buffer.length >= READ_AHEAD_CHUNKS) {
              await new Promise<void>(resolve => (wakeProducer = resolve));
              continue;
            }
            const result = await iterator.next();
            if (closed) return;
            const sent = Math.max(sim.now() + latency, lineFreeAt);
            if (result.done) {
              buffer.push({ result, arrival: sent });
              wake('consumer');
              return;
            }
            lineFreeAt = sent + transferMs(sim.profile, estimateSize(result.value));
            buffer.push({ result, arrival: lineFreeAt });
            wake('consumer');
          }
        } catch (error) {
          buffer.push({ error, arrival: Math.max(sim.now() + latency, lineFreeAt) });
          wake('consumer');
        }
      };
      return {
        async next(): Promise<IteratorResult<T>> {
          if (closed) return { done: true, value: undefined };
          if (failed) {
            closed = true;
            await sleep(latency - (sim.now() - startedAt), sim.signal);
            await iterator.return?.();
            throw new SimulatedNetworkError(sim.profile, sim.operation);
          }
          if (!pumping) {
            pumping = true;
            void pump();
          }
          while (buffer.length === 0) {
            await new Promise<void>(resolve => (wakeConsumer = resolve));
          }
          const slot = buffer.shift() as Slot<T>;
          wake('producer');
          await sleep(slot.arrival - sim.now(), sim.signal);
          if ('error' in slot) {
            closed = true;
            throw slot.error;
          }
          if (slot.result.done) closed = true;
          return slot.result;
        },
        async return(value?: unknown): Promise<IteratorResult<T>> {
          closed = true;
          buffer.length = 0;
          wake('producer');
          if (iterator.return) return iterator.return(value);
          return { done: true, value: value as T };
        },
      };
    },
  };
}

async function* readStream<T>(stream: ReadableStream<T>): AsyncGenerator<T> {
  const reader = stream.getReader();
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return;
      yield value;
    }
  } finally {
    // Reached on completion and on `return()`; cancelling releases the source.
    await reader.cancel().catch(() => undefined);
    reader.releaseLock();
  }
}

function delayReadableStream<T>(sim: Simulation, stream: ReadableStream<T>): ReadableStream<T> {
  const iterator = delayAsyncIterable(sim, readStream(stream))[Symbol.asyncIterator]();
  return new ReadableStream<T>({
    async pull(controller) {
      try {
        const { done, value } = await iterator.next();
        if (done) controller.close();
        else controller.enqueue(value);
      } catch (error) {
        controller.error(error);
      }
    },
    async cancel(reason) {
      await iterator.return?.(reason);
    },
  });
}

/**
 * Objects whose methods are wrapped recursively: plain objects and class
 * instances. Data containers and streams are left alone.
 */
function isServiceObject(value: unknown): value is object {
  if (typeof value !== 'object' || value === null) return false;
  if (Array.isArray(value) || ArrayBuffer.isView(value)) return false;
  if (
    value instanceof Date ||
    value instanceof RegExp ||
    value instanceof Map ||
    value instanceof Set ||
    value instanceof WeakMap ||
    value instanceof WeakSet ||
    value instanceof Error ||
    value instanceof ArrayBuffer
  ) {
    return false;
  }
  return !isThenable(value) && !isReadableStream(value) && !isAsyncIterable(value);
}

/**
 * Wrap injected stand-in services so their asynchronous operations follow
 * `profile` (by default the Storybook-selected `currentNetworkProfile`).
 * Under a profile that adds nothing (Instant) every call returns exactly what
 * the stand-in returned.
 */
export function withNetwork<T extends object>(
  services: T,
  profile: () => NetworkProfile = currentNetworkProfile,
  options: WithNetworkOptions = {},
): T {
  const random = options.random ?? Math.random;
  const now = options.now ?? Date.now;
  const proxies = new WeakMap<object, object>();

  const wrap = <O extends object>(target: O, path: string): O => {
    const existing = proxies.get(target);
    if (existing) return existing as O;
    const functions = new Map<PropertyKey, { original: unknown; wrapped: unknown }>();
    const proxy = new Proxy(target, {
      get(obj, prop, receiver) {
        const value: unknown = Reflect.get(obj, prop, receiver);
        // Proxy invariant: a non-configurable, non-writable data property
        // must read as its own value.
        const descriptor = Reflect.getOwnPropertyDescriptor(obj, prop);
        if (descriptor && !descriptor.configurable && descriptor.writable === false) return value;
        const name = `${path}.${String(prop)}`;
        if (typeof value === 'function') {
          const cached = functions.get(prop);
          if (cached && cached.original === value) return cached.wrapped;
          const original = value as (...args: unknown[]) => unknown;
          const wrapped = function (this: unknown, ...args: unknown[]): unknown {
            const self = this === proxy || this === undefined ? obj : this;
            const active = profile();
            if (isInstant(active)) return original.apply(self, args);
            const sim: Simulation = {
              profile: active,
              random,
              now,
              operation: name,
              signal: findSignal(args),
            };
            const result: unknown = original.apply(self, args);
            if (isThenable(result)) return delayPromise(sim, () => result);
            if (isReadableStream(result)) return delayReadableStream(sim, result);
            if (isAsyncIterable(result)) return delayAsyncIterable(sim, result);
            return result;
          };
          functions.set(prop, { original: value, wrapped });
          return wrapped;
        }
        if (isServiceObject(value)) return wrap(value, name);
        return value;
      },
    });
    proxies.set(target, proxy);
    return proxy;
  };

  return wrap(services, 'services');
}

export interface StreamOfOptions {
  /** Items per chunk; 1 by default. */
  chunkSize?: number;
  /**
   * Milliseconds the source waits before producing each chunk after the
   * first: time the server spends generating it, independent of the network.
   */
  intervalMs?: number;
}

/**
 * Turn a fixture array into a stream of chunks (arrays of up to `chunkSize`
 * items), for stand-in operations that stream their response. Wrapped by
 * `withNetwork`, the chunks then arrive at the selected profile's pace.
 */
export function streamOf<T>(
  items: readonly T[],
  options: StreamOfOptions = {},
): AsyncIterable<T[]> {
  const chunkSize = Math.max(1, Math.floor(options.chunkSize ?? 1));
  const intervalMs = Math.max(0, options.intervalMs ?? 0);
  return {
    async *[Symbol.asyncIterator]() {
      for (let start = 0; start < items.length; start += chunkSize) {
        if (start > 0 && intervalMs > 0) await sleep(intervalMs);
        yield items.slice(start, start + chunkSize);
      }
    },
  };
}
