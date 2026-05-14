/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Context, Effect, Layer } from 'effect';

/**
 * Clock service interface providing time-related operations.
 * Allows for deterministic testing via TestClock implementation.
 */
// eslint-disable-next-line @typescript-eslint/no-unsafe-declaration-merging
export interface Clock {
  /**
   * Returns the current timestamp in milliseconds since epoch.
   * In LiveClock, this returns Date.now().
   * In TestClock, this returns a simulated time managed via FiberRef.
   */
  readonly now: Effect.Effect<number>;

  /**
   * Schedules a callback to execute after the specified delay in milliseconds.
   * Returns a handle that can be used to cancel the timeout.
   *
   * @param callback - The function to execute after the delay
   * @param delayMs - The delay in milliseconds
   * @returns Effect that yields a timeout handle for cancellation
   */
  readonly setTimeout: (callback: () => void, delayMs: number) => Effect.Effect<TimeoutHandle>;

  /**
   * Cancels a previously scheduled timeout.
   *
   * @param handle - The timeout handle returned from setTimeout
   * @returns Effect that clears the timeout
   */
  readonly clearTimeout: (handle: TimeoutHandle) => Effect.Effect<void>;

  /**
   * Schedules a callback to execute repeatedly at the specified interval in milliseconds.
   * Returns a handle that can be used to cancel the interval.
   *
   * @param callback - The function to execute at each interval
   * @param intervalMs - The interval in milliseconds
   * @returns Effect that yields an interval handle for cancellation
   */
  readonly setInterval: (callback: () => void, intervalMs: number) => Effect.Effect<IntervalHandle>;

  /**
   * Cancels a previously scheduled interval.
   *
   * @param handle - The interval handle returned from setInterval
   * @returns Effect that clears the interval
   */
  readonly clearInterval: (handle: IntervalHandle) => Effect.Effect<void>;
}

/**
 * Type representing a timeout handle.
 * In LiveClock, this is NodeJS.Timeout.
 * In TestClock, this is a unique identifier.
 */
export type TimeoutHandle = NodeJS.Timeout | number;

/**
 * Type representing an interval handle.
 * In LiveClock, this is NodeJS.Timeout.
 * In TestClock, this is a unique identifier.
 */
export type IntervalHandle = NodeJS.Timeout | number;

/**
 * Clock service context tag for dependency injection.
 */
// eslint-disable-next-line @typescript-eslint/no-unsafe-declaration-merging
export class Clock extends Context.Tag('Clock')<Clock, Clock>() {}

/**
 * LiveClock implementation that uses real system time (Date.now()).
 * This is the production implementation used in the application.
 */
const LiveClockImpl = {
  now: Effect.sync(() => Date.now()),
  setTimeout: (callback: () => void, delayMs: number) =>
    Effect.sync(() => setTimeout(callback, delayMs)),
  clearTimeout: (handle: TimeoutHandle) =>
    Effect.sync(() => clearTimeout(handle as NodeJS.Timeout)),
  setInterval: (callback: () => void, intervalMs: number) =>
    Effect.sync(() => setInterval(callback, intervalMs)),
  clearInterval: (handle: IntervalHandle) =>
    Effect.sync(() => clearInterval(handle as NodeJS.Timeout)),
};

/**
 * Live Clock Layer for production use.
 * Uses real system time (Date.now()) and standard setTimeout/clearTimeout.
 */
export const LiveClock: Layer.Layer<Clock> = Layer.succeed(Clock, LiveClockImpl as any);

/**
 * Gets the live Clock instance for use in non-Effect contexts (e.g., React/SolidJS hooks).
 * This allows hooks and components to access Clock without creating an Effect Runtime.
 *
 * @returns LiveClockImpl instance that can be used directly
 */
export const getLiveClock = (): Clock => LiveClockImpl as Clock;

/**
 * Shared mutable state for TestClock.
 *
 * IMPORTANT: We use simple mutable state instead of FiberRefs because LiveStore
 * calls Effect.runSync() from outside an Effect context. Each runSync() call creates
 * a new fiber with its own FiberRef values, which would be disconnected from the test's
 * fiber state. Using shared mutable state ensures all operations (from tests and from
 * LiveStore) access the same time and timeout state.
 *
 * This is safe because TestClock is only used in single-threaded test environments.
 */
const testClockState = {
  time: 0,
  timeouts: new Map<number, { time: number; callback: () => void }>(),
  intervals: new Map<number, { intervalMs: number; callback: () => void; nextFireTime: number }>(),
  nextTimeoutId: 1,
};

/**
 * TestClock implementation for deterministic testing.
 * Time is managed via shared mutable state and advanced explicitly via advanceTime.
 *
 * Uses mutable state instead of FiberRefs to work with LiveStore's Effect.runSync() calls.
 */
export const TestClockImpl = {
  now: Effect.sync(() => testClockState.time),
  setTimeout: (callback: () => void, delayMs: number) =>
    Effect.sync(() => {
      const currentTime = testClockState.time;
      const id = testClockState.nextTimeoutId++;

      // Schedule the timeout
      testClockState.timeouts.set(id, { time: currentTime + delayMs, callback });

      return id as TimeoutHandle;
    }),
  clearTimeout: (handle: TimeoutHandle) =>
    Effect.sync(() => {
      testClockState.timeouts.delete(handle as number);
    }),
  setInterval: (callback: () => void, intervalMs: number) =>
    Effect.sync(() => {
      const currentTime = testClockState.time;
      const id = testClockState.nextTimeoutId++;

      // Schedule the interval
      testClockState.intervals.set(id, {
        intervalMs,
        callback,
        nextFireTime: currentTime + intervalMs,
      });

      return id as IntervalHandle;
    }),
  clearInterval: (handle: IntervalHandle) =>
    Effect.sync(() => {
      testClockState.intervals.delete(handle as number);
    }),
};

/**
 * Test Clock Layer for deterministic testing.
 * Time is managed via FiberRef and can be advanced explicitly.
 */
export const TestClock: Layer.Layer<Clock> = Layer.succeed(Clock, TestClockImpl as any);

/**
 * Advances test time by the specified amount and executes any scheduled timeouts
 * and intervals that should fire during this period.
 *
 * @param deltaMs - The amount of time to advance in milliseconds
 * @returns Effect that advances time and executes scheduled callbacks
 */
export const advanceTime = (deltaMs: number): Effect.Effect<void> =>
  Effect.sync(() => {
    const newTime = testClockState.time + deltaMs;
    testClockState.time = newTime;

    // Execute any timeouts that should fire
    const toExecute: Array<() => void> = [];

    for (const [id, { time, callback }] of testClockState.timeouts.entries()) {
      if (time <= newTime) {
        toExecute.push(callback);
        testClockState.timeouts.delete(id);
      }
    }

    // Execute any intervals that should fire
    for (const [_id, interval] of testClockState.intervals.entries()) {
      while (interval.nextFireTime <= newTime) {
        toExecute.push(interval.callback);
        interval.nextFireTime += interval.intervalMs;
      }
    }

    // Execute callbacks synchronously
    for (const callback of toExecute) {
      callback();
    }
  });

/**
 * Resets test time to the specified value (default 0).
 * Useful for test setup and cleanup.
 *
 * @param time - The time to reset to (default 0)
 * @returns Effect that resets the test time
 */
export const resetTestTime = (time = 0): Effect.Effect<void> =>
  Effect.sync(() => {
    testClockState.time = time;
    testClockState.timeouts.clear();
    testClockState.intervals.clear();
    testClockState.nextTimeoutId = 1;
  });

/**
 * Advances test time and waits for async effects to complete.
 *
 * CRITICAL: When advancing time triggers timeouts that call async functions
 * (like flushDraftSave), we need to wait for those async operations to complete.
 * This helper uses multiple setImmediate calls to ensure all microtasks and
 * macrotasks have finished executing.
 *
 * @param ms - The amount of time to advance in milliseconds
 * @returns Promise that resolves after time is advanced and async effects complete
 */
export async function advanceTimeAndFlush(ms: number): Promise<void> {
  await Effect.runPromise(advanceTime(ms));
  // Wait for async callbacks triggered by timeouts to complete
  // Multiple setImmediate calls ensure we wait for promise chains
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
}
