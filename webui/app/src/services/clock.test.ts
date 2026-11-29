/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect, vi } from 'vitest';
import { Effect } from 'effect';
import {
  Clock,
  LiveClock,
  TestClock,
  advanceTime,
  resetTestTime,
} from '@agent-harbor/webui-shared/services/clock';

describe('Clock Service', () => {
  describe('test_clock_live_returns_real_time', () => {
    it('should return real Date.now() time', async () => {
      // Spy on Date.now to verify it's being called
      const dateSpy = vi.spyOn(Date, 'now');
      const realTime = Date.now();
      dateSpy.mockReturnValue(realTime);

      // Get current time from Clock service
      const program = Effect.gen(function* () {
        const clock = yield* Clock;
        return yield* clock.now;
      });

      const time = await Effect.runPromise(Effect.provide(program, LiveClock));

      // Verify it matches Date.now()
      expect(time).toBe(realTime);
      expect(dateSpy).toHaveBeenCalled();

      dateSpy.mockRestore();
    });

    it('should execute setTimeout with real timers', async () => {
      let executed = false;

      const program = Effect.gen(function* () {
        const clock = yield* Clock;
        yield* clock.setTimeout(() => {
          executed = true;
        }, 10);
      });

      await Effect.runPromise(Effect.provide(program, LiveClock));

      // Wait for the timeout to execute
      await new Promise(resolve => setTimeout(resolve, 20));

      expect(executed).toBe(true);
    });

    it('should clear timeout correctly', async () => {
      let executed = false;

      const program = Effect.gen(function* () {
        const clock = yield* Clock;
        const handle = yield* clock.setTimeout(() => {
          executed = true;
        }, 10);
        yield* clock.clearTimeout(handle);
      });

      await Effect.runPromise(Effect.provide(program, LiveClock));

      // Wait longer than the timeout would have taken
      await new Promise(resolve => setTimeout(resolve, 20));

      // Should not have executed because we cleared it
      expect(executed).toBe(false);
    });
  });

  describe('test_clock_test_advances_deterministically', () => {
    it('should advance time deterministically via FiberRef', async () => {
      const program = Effect.gen(function* () {
        // Reset test time to 0
        yield* resetTestTime(0);

        const clock = yield* Clock;

        // Get initial time
        const time1 = yield* clock.now;
        expect(time1).toBe(0);

        // Advance time by 1000ms
        yield* advanceTime(1000);

        // Get new time
        const time2 = yield* clock.now;
        expect(time2).toBe(1000);

        // Advance again by 500ms
        yield* advanceTime(500);

        const time3 = yield* clock.now;
        return time3;
      });

      const result = await Effect.runPromise(Effect.provide(program, TestClock));
      expect(result).toBe(1500);
    });

    it('should execute timeouts when time advances past their scheduled time', async () => {
      const executed: number[] = [];

      const program = Effect.gen(function* () {
        yield* resetTestTime(0);

        const clock = yield* Clock;

        // Schedule timeout at 100ms
        yield* clock.setTimeout(() => {
          executed.push(1);
        }, 100);

        // Schedule timeout at 500ms
        yield* clock.setTimeout(() => {
          executed.push(2);
        }, 500);

        // Schedule timeout at 250ms
        yield* clock.setTimeout(() => {
          executed.push(3);
        }, 250);

        // No timeouts should have executed yet
        expect(executed).toEqual([]);

        // Advance to 100ms - first timeout should fire
        yield* advanceTime(100);
        expect(executed).toEqual([1]);

        // Advance by 150ms more (total 250ms) - third timeout should fire
        yield* advanceTime(150);
        expect(executed).toEqual([1, 3]);

        // Advance by 250ms more (total 500ms) - second timeout should fire
        yield* advanceTime(250);
        expect(executed).toEqual([1, 3, 2]);
      });

      await Effect.runPromise(Effect.provide(program, TestClock));
    });

    it('should not execute cleared timeouts', async () => {
      const executed: number[] = [];

      const program = Effect.gen(function* () {
        yield* resetTestTime(0);

        const clock = yield* Clock;

        // Schedule timeout at 100ms
        const handle = yield* clock.setTimeout(() => {
          executed.push(1);
        }, 100);

        // Clear it immediately
        yield* clock.clearTimeout(handle);

        // Advance past the timeout time
        yield* advanceTime(200);

        // Should not have executed
        expect(executed).toEqual([]);
      });

      await Effect.runPromise(Effect.provide(program, TestClock));
    });

    it('should handle multiple calls to resetTestTime', async () => {
      const program = Effect.gen(function* () {
        const clock = yield* Clock;

        // Set time to 5000
        yield* resetTestTime(5000);
        let time = yield* clock.now;
        expect(time).toBe(5000);

        // Reset to 0
        yield* resetTestTime(0);
        time = yield* clock.now;
        expect(time).toBe(0);

        // Reset to 10000
        yield* resetTestTime(10000);
        time = yield* clock.now;
        return time;
      });

      const result = await Effect.runPromise(Effect.provide(program, TestClock));
      expect(result).toBe(10000);
    });

    it('should clear all timeouts when resetTestTime is called', async () => {
      const executed: number[] = [];

      const program = Effect.gen(function* () {
        yield* resetTestTime(0);

        const clock = yield* Clock;

        // Schedule multiple timeouts
        yield* clock.setTimeout(() => {
          executed.push(1);
        }, 100);
        yield* clock.setTimeout(() => {
          executed.push(2);
        }, 200);

        // Reset time before any timeouts fire
        yield* resetTestTime(0);

        // Advance time - no timeouts should fire because they were cleared
        yield* advanceTime(300);
        expect(executed).toEqual([]);
      });

      await Effect.runPromise(Effect.provide(program, TestClock));
    });
  });

  describe('test_runtime_composes_services', () => {
    it('should compose Clock service via Runtime', async () => {
      const program = Effect.gen(function* () {
        // Access Clock service from the Runtime
        const clock = yield* Clock;

        // Use the service
        const time = yield* clock.now;

        return time;
      });

      const result = await Effect.runPromise(Effect.provide(program, TestClock));

      // Verify we can access the service through the runtime
      expect(typeof result).toBe('number');
    });

    it('should allow swapping Live and Test implementations', async () => {
      // Test that we can easily swap between implementations
      const testProgram = Effect.gen(function* () {
        const clock = yield* Clock;
        return yield* clock.now;
      });

      // Run with TestClock
      const testWithSetup = Effect.gen(function* () {
        yield* resetTestTime(42);
        return yield* testProgram;
      });
      const testResult = await Effect.runPromise(Effect.provide(testWithSetup, TestClock));
      expect(testResult).toBe(42);

      // Run with LiveClock
      const liveResult = await Effect.runPromise(Effect.provide(testProgram, LiveClock));
      expect(liveResult).toBeGreaterThan(0); // Real timestamp
      expect(liveResult).toBeCloseTo(Date.now(), -2); // Within ~100ms
    });
  });
});
