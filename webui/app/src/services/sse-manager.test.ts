/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect } from 'vitest';
import { Effect, Stream } from 'effect';
import {
  SSEManager,
  TestSSEManager,
  createMockEventSourceFactory,
} from './sse-manager';
import type { SessionEvent } from '~/lib/api';

describe('SSEManager Service', () => {
  describe('test_sse_manager_creates_streams', () => {
    it('should create Effect Streams for session events', async () => {
      const mock = createMockEventSourceFactory();
      const testLayer = TestSSEManager(mock.factory);

      const events: SessionEvent[] = [];

      const program = Effect.gen(function* () {
        const manager = yield* SSEManager;
        const stream = manager.subscribe('session-123');

        // Take first 3 events from the stream
        yield* Stream.runForEach(Stream.take(stream, 3), (event) =>
          Effect.sync(() => {
            events.push(event);
          }),
        );
      });

      // Run the program in the background
      const fiber = Effect.runFork(Effect.provide(program, testLayer));

      // Wait a bit for subscription to be established
      await new Promise((resolve) => setTimeout(resolve, 10));

      // Emit events
      mock.emit('session-123', { type: 'thinking', thought: 'Event 1' } as SessionEvent);
      mock.emit('session-123', { type: 'thinking', thought: 'Event 2' } as SessionEvent);
      mock.emit('session-123', { type: 'thinking', thought: 'Event 3' } as SessionEvent);

      // Wait for the fiber to complete
      await Effect.runPromise(fiber.await);

      // Verify events were received
      expect(events).toHaveLength(3);
      expect(events[0]).toEqual({ type: 'thinking', thought: 'Event 1' });
      expect(events[1]).toEqual({ type: 'thinking', thought: 'Event 2' });
      expect(events[2]).toEqual({ type: 'thinking', thought: 'Event 3' });
    });

    it('should handle multiple subscribers to the same session', async () => {
      const mock = createMockEventSourceFactory();
      const testLayer = TestSSEManager(mock.factory);

      const events1: SessionEvent[] = [];
      const events2: SessionEvent[] = [];

      const program1 = Effect.gen(function* () {
        const manager = yield* SSEManager;
        const stream = manager.subscribe('session-123');

        yield* Effect.timeout(
          Stream.runForEach(Stream.take(stream, 2), (event) =>
            Effect.sync(() => {
              events1.push(event);
            }),
          ),
          1000,
        );
      });

      const program2 = Effect.gen(function* () {
        const manager = yield* SSEManager;
        const stream = manager.subscribe('session-123');

        yield* Effect.timeout(
          Stream.runForEach(Stream.take(stream, 2), (event) =>
            Effect.sync(() => {
              events2.push(event);
            }),
          ),
          1000,
        );
      });

      // Run both programs
      const fiber1 = Effect.runFork(Effect.provide(program1, testLayer));
      const fiber2 = Effect.runFork(Effect.provide(program2, testLayer));

      // Wait for subscriptions to be established
      await new Promise((resolve) => setTimeout(resolve, 10));

      // Check stats - should have 2 subscribers for the same session
      const statsProgram = Effect.gen(function* () {
        const manager = yield* SSEManager;
        return yield* manager.getStats();
      });

      const stats = await Effect.runPromise(Effect.provide(statsProgram, testLayer));
      expect(stats.activeSessions).toBe(1);
      expect(stats.sessions[0]!.subscriberCount).toBe(2);

      // Emit events
      mock.emit('session-123', { type: 'thinking', thought: 'Event 1' } as SessionEvent);
      mock.emit('session-123', { type: 'thinking', thought: 'Event 2' } as SessionEvent);

      // Wait for fibers to complete
      await Promise.all([Effect.runPromise(fiber1.await), Effect.runPromise(fiber2.await)]);

      // Both subscribers should receive the same events
      expect(events1).toHaveLength(2);
      expect(events2).toHaveLength(2);
      expect(events1).toEqual(events2);
    });

    it('should handle different sessions independently', async () => {
      const mock = createMockEventSourceFactory();
      const testLayer = TestSSEManager(mock.factory);

      const session1Events: SessionEvent[] = [];
      const session2Events: SessionEvent[] = [];

      const program1 = Effect.gen(function* () {
        const manager = yield* SSEManager;
        const stream = manager.subscribe('session-1');

        yield* Stream.runForEach(Stream.take(stream, 2), (event) =>
          Effect.sync(() => {
            session1Events.push(event);
          }),
        );
      });

      const program2 = Effect.gen(function* () {
        const manager = yield* SSEManager;
        const stream = manager.subscribe('session-2');

        yield* Stream.runForEach(Stream.take(stream, 2), (event) =>
          Effect.sync(() => {
            session2Events.push(event);
          }),
        );
      });

      // Run both programs
      const fiber1 = Effect.runFork(Effect.provide(program1, testLayer));
      const fiber2 = Effect.runFork(Effect.provide(program2, testLayer));

      // Wait for subscriptions
      await new Promise((resolve) => setTimeout(resolve, 10));

      // Emit events to different sessions
      mock.emit('session-1', { type: 'thinking', thought: 'Session 1 Event 1' } as SessionEvent);
      mock.emit('session-2', { type: 'thinking', thought: 'Session 2 Event 1' } as SessionEvent);
      mock.emit('session-1', { type: 'thinking', thought: 'Session 1 Event 2' } as SessionEvent);
      mock.emit('session-2', { type: 'thinking', thought: 'Session 2 Event 2' } as SessionEvent);

      // Wait for completion
      await Promise.all([Effect.runPromise(fiber1.await), Effect.runPromise(fiber2.await)]);

      // Verify each session received only its own events
      expect(session1Events).toHaveLength(2);
      expect(session2Events).toHaveLength(2);

      expect((session1Events[0] as any).thought).toBe('Session 1 Event 1');
      expect((session1Events[1] as any).thought).toBe('Session 1 Event 2');
      expect((session2Events[0] as any).thought).toBe('Session 2 Event 1');
      expect((session2Events[1] as any).thought).toBe('Session 2 Event 2');
    });

    it('should cleanup when stream is interrupted', async () => {
      const mock = createMockEventSourceFactory();
      const testLayer = TestSSEManager(mock.factory);

      const program = Effect.gen(function* () {
        const manager = yield* SSEManager;
        const stream = manager.subscribe('session-123');

        // Take only 1 event then stop
        yield* Effect.timeout(Stream.runForEach(Stream.take(stream, 1), () => Effect.void), 1000);
      });

      const fiber = Effect.runFork(Effect.provide(program, testLayer));

      // Wait for subscription
      await new Promise((resolve) => setTimeout(resolve, 10));

      // Emit event
      mock.emit('session-123', { type: 'thinking', thought: 'Event 1' } as SessionEvent);

      // Wait for completion
      await Effect.runPromise(fiber.await);

      // Give cleanup a moment to run
      await new Promise((resolve) => setTimeout(resolve, 10));

      // Check that connection was cleaned up
      const statsProgram = Effect.gen(function* () {
        const manager = yield* SSEManager;
        return yield* manager.getStats();
      });

      const stats = await Effect.runPromise(Effect.provide(statsProgram, testLayer));
      expect(stats.activeSessions).toBe(0);
    });

    it('should handle errors in the event stream', async () => {
      const mock = createMockEventSourceFactory();
      const testLayer = TestSSEManager(mock.factory);

      const program = Effect.gen(function* () {
        const manager = yield* SSEManager;
        const stream = manager.subscribe('session-123');

        // This should fail when we emit an error
        yield* Stream.runForEach(stream, () => Effect.void);
      });

      // Run the program in the background
      Effect.runFork(Effect.provide(program, testLayer));

      // Wait for subscription to be established
      await new Promise((resolve) => setTimeout(resolve, 10));

      // Emit an error - this should cause the first subscriber's stream to fail
      mock.error('session-123', new Error('Connection failed'));

      // Wait a bit for the error to propagate
      await new Promise((resolve) => setTimeout(resolve, 10));

      // Run a new subscription and verify it fails on error
      const program2 = Effect.gen(function* () {
        const manager = yield* SSEManager;
        const stream = manager.subscribe('session-456');

        yield* Stream.runForEach(stream, () => Effect.void);
      });

      const fiber2 = Effect.runFork(Effect.provide(program2, testLayer));

      // Wait for subscription
      await new Promise((resolve) => setTimeout(resolve, 10));

      // Emit error to this new session
      mock.error('session-456', new Error('Connection lost'));

      // This should fail with the error
      const result = await Effect.runPromise(fiber2.await);
      expect(result._tag).toBe('Failure');
    });

    it('should provide connection statistics', async () => {
      const mock = createMockEventSourceFactory();
      const testLayer = TestSSEManager(mock.factory);

      // Start a subscription
      const program = Effect.gen(function* () {
        const manager = yield* SSEManager;
        const stream = manager.subscribe('session-123');

        yield* Stream.runForEach(Stream.take(stream, 1), () => Effect.void);
      });

      const fiber = Effect.runFork(Effect.provide(program, testLayer));

      // Wait for subscription
      await new Promise((resolve) => setTimeout(resolve, 10));

      // Check stats
      const statsProgram = Effect.gen(function* () {
        const manager = yield* SSEManager;
        return yield* manager.getStats();
      });

      const stats = await Effect.runPromise(Effect.provide(statsProgram, testLayer));
      expect(stats.activeSessions).toBe(1);
      expect(stats.sessions).toHaveLength(1);
      expect(stats.sessions[0]!.sessionId).toBe('session-123');
      expect(stats.sessions[0]!.subscriberCount).toBe(1);

      // Complete the subscription
      mock.emit('session-123', { type: 'thinking', thought: 'Event' } as SessionEvent);
      await Effect.runPromise(fiber.await);

      // Stats should now show no active connections
      const stats2 = await Effect.runPromise(Effect.provide(statsProgram, testLayer));
      expect(stats2.activeSessions).toBe(0);
    });
  });
});
