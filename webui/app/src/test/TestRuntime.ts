/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { TestClockImpl } from '@agent-harbor/webui-shared/services/clock';
import { createApiClientService } from '~/services/api-client';
import type { apiClient } from '~/lib/api';
import type { Clock } from '@agent-harbor/webui-shared/services/clock';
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
  const fullClient = new Proxy(mockApiClient as unknown as typeof apiClient, {
    get(target, prop) {
      if (prop in target) {
        return (target as unknown as Record<string | symbol, unknown>)[prop];
      }
      return () => {
        throw new Error(`Mock API client method ${String(prop)} not implemented`);
      };
    },
  });

  // Create services directly without using Effect Runtime
  // This avoids the FiberRef issues that occur with Layer.toRuntime()
  const clock = TestClockImpl as Clock;
  const apiClient = createApiClientService(
    fullClient as unknown as Parameters<typeof createApiClientService>[0],
  ) as unknown as ApiClient;

  return { clock, apiClient };
}
