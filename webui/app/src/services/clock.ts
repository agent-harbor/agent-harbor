/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Context, Effect, Layer, FiberRef } from 'effect';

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
  readonly setTimeout: (
    callback: () => void,
    delayMs: number,
  ) => Effect.Effect<TimeoutHandle>;

  /**
   * Cancels a previously scheduled timeout.
   *
   * @param handle - The timeout handle returned from setTimeout
   * @returns Effect that clears the timeout
   */
  readonly clearTimeout: (handle: TimeoutHandle) => Effect.Effect<void>;
}

/**
 * Type representing a timeout handle.
 * In LiveClock, this is NodeJS.Timeout.
 * In TestClock, this is a unique identifier.
 */
export type TimeoutHandle = NodeJS.Timeout | number;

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
};

/**
 * Live Clock Layer for production use.
 * Uses real system time (Date.now()) and standard setTimeout/clearTimeout.
 */
export const LiveClock: Layer.Layer<Clock> = Layer.succeed(Clock, LiveClockImpl as any);

/**
 * FiberRef for managing test time across fibers.
 * This allows deterministic time management in tests.
 */
const TestTime = FiberRef.unsafeMake<number>(0);

/**
 * FiberRef for tracking scheduled timeouts in tests.
 * Maps timeout IDs to their scheduled execution time and callback.
 */
const TestTimeouts = FiberRef.unsafeMake<Map<number, { time: number; callback: () => void }>>(
  new Map(),
);

/**
 * FiberRef for generating unique timeout IDs in tests.
 */
const NextTimeoutId = FiberRef.unsafeMake<number>(1);

/**
 * TestClock implementation for deterministic testing.
 * Time is managed via FiberRef and advanced explicitly via advanceTime.
 */
export const TestClockImpl = {
  now: FiberRef.get(TestTime),
  setTimeout: (callback: () => void, delayMs: number) =>
    Effect.gen(function* () {
      const currentTime = yield* FiberRef.get(TestTime);
      const timeouts = yield* FiberRef.get(TestTimeouts);
      const id = yield* FiberRef.get(NextTimeoutId);

      // Schedule the timeout
      const newTimeouts = new Map(timeouts);
      newTimeouts.set(id, { time: currentTime + delayMs, callback });
      yield* FiberRef.set(TestTimeouts, newTimeouts);

      // Increment the ID counter
      yield* FiberRef.set(NextTimeoutId, id + 1);

      return id as TimeoutHandle;
    }),
  clearTimeout: (handle: TimeoutHandle) =>
    Effect.gen(function* () {
      const timeouts = yield* FiberRef.get(TestTimeouts);
      const newTimeouts = new Map(timeouts);
      newTimeouts.delete(handle as number);
      yield* FiberRef.set(TestTimeouts, newTimeouts);
    }),
};

/**
 * Test Clock Layer for deterministic testing.
 * Time is managed via FiberRef and can be advanced explicitly.
 */
export const TestClock: Layer.Layer<Clock> = Layer.succeed(Clock, TestClockImpl as any);

/**
 * Advances test time by the specified amount and executes any scheduled timeouts
 * that should fire during this period.
 *
 * @param deltaMs - The amount of time to advance in milliseconds
 * @returns Effect that advances time and executes scheduled callbacks
 */
export const advanceTime = (deltaMs: number): Effect.Effect<void> =>
  Effect.gen(function* () {
    const currentTime = yield* FiberRef.get(TestTime);
    const newTime = currentTime + deltaMs;
    yield* FiberRef.set(TestTime, newTime);

    // Execute any timeouts that should fire
    const timeouts = yield* FiberRef.get(TestTimeouts);
    const toExecute: Array<() => void> = [];
    const newTimeouts = new Map(timeouts);

    for (const [id, { time, callback }] of timeouts.entries()) {
      if (time <= newTime) {
        toExecute.push(callback);
        newTimeouts.delete(id);
      }
    }

    yield* FiberRef.set(TestTimeouts, newTimeouts);

    // Execute callbacks (outside the Effect to maintain synchronicity)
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
  Effect.gen(function* () {
    yield* FiberRef.set(TestTime, time);
    yield* FiberRef.set(TestTimeouts, new Map());
    yield* FiberRef.set(NextTimeoutId, 1);
  });
