/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { TestClockImpl } from '~/services/clock';
import { createApiClientService } from '~/services/api-client';
import type { apiClient } from '~/lib/api';
import type { Clock } from '~/services/clock';
import type { ApiClient } from '~/services/api-client';

/**
 * Test runtime configuration options.
 * Allows customizing which services to use in tests.
 */
export interface TestRuntimeOptions {
  /**
   * Mock API client implementation.
   * If not provided, a proxy that throws for unimplemented methods is used.
   */
  mockApiClient?: Partial<typeof apiClient>;

  /**
   * Whether to include Storage in the runtime.
   * Default: true
   */
  includeStorage?: boolean;
}

/**
 * Test runtime result containing services for LiveStore.
 */
export interface TestRuntimeResult {
  /**
   * Clock service (TestClock implementation).
   */
  clock: any;

  /**
   * ApiClient service (mock implementation).
   */
  apiClient: any;
}

/**
 * Creates a test runtime with all required services for testing LiveStore.
 *
 * This factory composes TestClock, TestApiClient, TestSSEManager, and TestStorage
 * into a single runtime that can be injected into LiveStore or other Effect-based code.
 *
 * Example usage:
 * ```typescript
 * const { runtime, sseControl } = await createTestRuntime({
 *   mockApiClient: {
 *     createDraft: vi.fn().mockResolvedValue({ id: 'draft-1', ... }),
 *     updateDraft: vi.fn().mockResolvedValue({ id: 'draft-1', ... }),
 *   }
 * });
 *
 * const store = new LiveStore(runtime);
 * store.initialize({ sessions: [], drafts: [] });
 *
 * // Emit SSE events in tests
 * sseControl.emit('session-1', { type: 'thinking', thought: 'Test thought' });
 * ```
 *
 * @param options - Configuration options for the test runtime
 * @returns Promise resolving to TestRuntimeResult with runtime and controls
 */
export async function createTestRuntime(
  options: TestRuntimeOptions = {},
): Promise<TestRuntimeResult> {
  const { mockApiClient = {} } = options;

  // Create proxy client for unimplemented methods
  const fullClient = new Proxy(mockApiClient as typeof apiClient, {
    get(target, prop) {
      if (prop in target) {
        return target[prop as keyof typeof mockApiClient];
      }
      return () => {
        throw new Error(`Mock API client method ${String(prop)} not implemented`);
      };
    },
  });

  // Create services directly without using Effect Runtime
  // This avoids the FiberRef issues that occur with Layer.toRuntime()
  const clock = TestClockImpl as Clock;
  const apiClient = createApiClientService(fullClient) as ApiClient;

  return { clock, apiClient };
}

/**
 * Creates a test runtime synchronously by composing layers without converting to Runtime.
 * This returns a Layer that can be provided to Effect programs.
 *
 * Use this when you want to work with Effect.provide() directly instead of
 * passing Runtime to LiveStore.
 *
 * Example:
 * ```typescript
 * const testLayer = createTestRuntimeLayer({ mockApiClient: { ... } });
 *
 * const program = Effect.gen(function* () {
 *   const clock = yield* Clock;
 *   const api = yield* ApiClient;
 *   // ... your test logic
 * });
 *
 * await Effect.runPromise(Effect.provide(program, testLayer));
 * ```
 *
 * @param options - Configuration options for the test runtime
 * @returns Composed Layer with all test services
 */
export function createTestRuntimeLayer(options: TestRuntimeOptions = {}): Layer.Layer<any> {
  const { mockApiClient = {}, includeStorage = true } = options;

  const layers = [TestClock, TestApiClient(mockApiClient)];

  if (includeStorage) {
    layers.push(TestStorage());
  }

  return Layer.mergeAll(...(layers as [any, any, ...any[]]));
}
