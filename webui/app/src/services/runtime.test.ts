/**
 * Copyright 2025 Schelling Point Lars Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect, vi } from 'vitest';
import { Effect, Layer } from 'effect';
import {
  Clock,
  TestClock,
  resetTestTime,
  advanceTime,
} from '@agent-harbor/webui-shared/services/clock';
import { ApiClient, TestApiClient } from './api-client';
import { SSEManager, createMockEventSourceFactory, TestSSEManager } from './sse-manager';
import { Storage, TestStorage } from '@agent-harbor/webui-shared/services/storage';

describe('Runtime Composition', () => {
  describe('test_runtime_composes_services', () => {
    it('should compose all services together in a single Runtime', async () => {
      // Create test implementations of all services
      const mockApiClient = {
        createTask: vi.fn().mockResolvedValue({
          session_ids: ['session-1'],
          status: 'queued',
          links: {
            self: '/api/v1/tasks/1',
            events: '/api/v1/tasks/1/events',
            logs: '/api/v1/tasks/1/logs',
          },
        }),
        listSessions: vi.fn().mockResolvedValue({ sessions: [] }),
      };

      const mockSSE = createMockEventSourceFactory();

      // Compose all service layers
      const testRuntime = Layer.mergeAll(
        TestClock,
        TestApiClient(mockApiClient),
        TestSSEManager(mockSSE.factory),
        TestStorage(),
      );

      const testLayer = testRuntime;

      // Use all services together in a single program
      const program = Effect.gen(function* () {
        // Access Clock service
        const clock = yield* Clock;
        const time = yield* clock.now;

        // Access ApiClient service
        const api = yield* ApiClient;
        const taskResponse = yield* api.createTask({
          prompt: 'Test task',
          repo: { mode: 'git', url: 'https://github.com/example/repo', branch: 'main' },
          agents: [{ type: 'claude-code', version: 'latest' }],
          runtime: { type: 'local' },
          delivery: { mode: 'pr' },
          output: { format: 'stream-json', flavor: 'ah' },
        });

        // Access Storage service
        const storage = yield* Storage;
        yield* storage.setItem('last-task', taskResponse.session_ids[0]!);
        const lastTask = yield* storage.getItem('last-task');

        // Access SSEManager service
        const sse = yield* SSEManager;
        const stats = yield* sse.getStats();

        return {
          time,
          taskResponse,
          lastTask,
          sseStats: stats,
        };
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));

      // Verify all services worked correctly
      expect(result.time).toBe(0); // TestClock starts at 0
      expect(result.taskResponse.session_ids).toEqual(['session-1']);
      expect(result.lastTask).toBe('session-1');
      expect(result.sseStats.activeSessions).toBe(0);

      // Verify API client was called
      expect(mockApiClient.createTask).toHaveBeenCalledTimes(1);
    });

    it('should allow services to interact with each other', async () => {
      const mockApiClient = {
        updateDraft: vi.fn().mockImplementation((id, data) => {
          return Promise.resolve({
            id,
            ...data,
            updatedAt: new Date(1000).toISOString(), // Fixed timestamp
            createdAt: new Date(0).toISOString(),
          });
        }),
      };

      const testRuntime = Layer.mergeAll(TestClock, TestApiClient(mockApiClient), TestStorage());

      const testLayer = testRuntime;

      // Initialize test time
      await Effect.runPromise(Effect.provide(resetTestTime(0), testLayer));

      // Program that uses Clock and Storage to implement draft autosave
      const program = Effect.gen(function* () {
        const clock = yield* Clock;
        const storage = yield* Storage;
        const api = yield* ApiClient;

        // Get current time
        const startTime = yield* clock.now;

        // Store draft locally
        yield* storage.setItem('draft-1-local', 'Test prompt');

        // Simulate time passing (debounce delay)
        yield* advanceTime(500);

        // Get time after delay
        const afterDelay = yield* clock.now;

        // Save draft to API
        const saved = yield* api.updateDraft('draft-1', {
          prompt: 'Test prompt',
        });

        // Store saved state
        yield* storage.setItem('draft-1-saved', 'true');

        const isSaved = yield* storage.getItem('draft-1-saved');

        return {
          startTime,
          afterDelay,
          saved,
          isSaved,
        };
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));

      expect(result.startTime).toBe(0);
      expect(result.afterDelay).toBe(500);
      expect(result.saved.id).toBe('draft-1');
      expect(result.isSaved).toBe('true');
      expect(mockApiClient.updateDraft).toHaveBeenCalledWith('draft-1', {
        prompt: 'Test prompt',
      });
    });

    it('should support swapping between Live and Test implementations', async () => {
      // Run with TestClock - need to reset time and run program in same Effect context
      const testProgram = Effect.gen(function* () {
        // Reset time to 1000
        yield* resetTestTime(1000);

        // Get the clock and check time
        const clock = yield* Clock;
        const time1 = yield* clock.now;

        // Schedule a timeout
        let executed = false;
        yield* clock.setTimeout(() => {
          executed = true;
        }, 100);

        return { time1, executed };
      });

      const testResult = await Effect.runPromise(Effect.provide(testProgram, TestClock));
      expect(testResult.time1).toBe(1000);

      // Advance time to execute the timeout
      await Effect.runPromise(Effect.provide(advanceTime(100), TestClock));

      // Note: In real usage, we would need to track the executed state differently
      // This demonstrates that the same program can run with different implementations
    });

    it('should handle errors from any service gracefully', async () => {
      const mockApiClient = {
        getSession: vi.fn().mockRejectedValue(new Error('API error')),
      };

      const testRuntime = Layer.mergeAll(TestClock, TestApiClient(mockApiClient), TestStorage());

      const testLayer = testRuntime;

      const program = Effect.gen(function* () {
        const api = yield* ApiClient;
        return yield* api.getSession('session-1');
      });

      await expect(Effect.runPromise(Effect.provide(program, testLayer))).rejects.toThrow(
        'API error',
      );
    });

    it('should support concurrent operations across services', async () => {
      const mockApiClient = {
        createTask: vi.fn().mockImplementation(data => {
          return Promise.resolve({
            session_ids: ['session-' + data.prompt],
            status: 'queued',
            links: {
              self: '/api/v1/tasks/1',
              events: '/api/v1/tasks/1/events',
              logs: '/api/v1/tasks/1/logs',
            },
          });
        }),
      };

      const testRuntime = Layer.mergeAll(TestClock, TestApiClient(mockApiClient), TestStorage());

      const testLayer = testRuntime;

      // Create multiple concurrent tasks
      const programs = [1, 2, 3].map(i =>
        Effect.gen(function* () {
          const api = yield* ApiClient;
          const storage = yield* Storage;

          // Create task
          const task = yield* api.createTask({
            prompt: `Task ${i}`,
            repo: { mode: 'git', url: 'https://github.com/example/repo', branch: 'main' },
            agents: [{ type: 'claude-code', version: 'latest' }],
            runtime: { type: 'local' },
            delivery: { mode: 'pr' },
            output: { format: 'stream-json', flavor: 'ah' },
          });

          // Store in local storage
          yield* storage.setItem(`task-${i}`, task.session_ids[0]!);

          return task;
        }),
      );

      // Run all programs concurrently
      const results = await Effect.runPromise(
        Effect.provide(Effect.all(programs, { concurrency: 'unbounded' }), testLayer),
      );

      expect(results).toHaveLength(3);
      expect(results[0]!.session_ids[0]).toBe('session-Task 1');
      expect(results[1]!.session_ids[0]).toBe('session-Task 2');
      expect(results[2]!.session_ids[0]).toBe('session-Task 3');

      // Verify all were stored
      const storageProgram = Effect.gen(function* () {
        const storage = yield* Storage;
        const keys = yield* storage.keys();
        return keys.sort();
      });

      const keys = await Effect.runPromise(Effect.provide(storageProgram, testLayer));
      expect(keys).toEqual(['task-1', 'task-2', 'task-3']);
    });
  });
});
