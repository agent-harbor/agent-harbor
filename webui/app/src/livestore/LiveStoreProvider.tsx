/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  createSignal,
  createEffect,
  onCleanup,
  Show,
  JSX,
  createContext,
  useContext,
} from 'solid-js';
import { makePersistedAdapter } from '@livestore/adapter-web';
import { createStorePromise, type Store } from '@livestore/livestore';
import { schema } from './schema';

// Import workers using Vite's worker import syntax
// @ts-expect-error -- Vite worker import syntax
// eslint-disable-next-line import-x/default
import LiveStoreWorker from './livestore.worker?worker';
// @ts-expect-error -- Vite shared worker import syntax
// eslint-disable-next-line import-x/default
import LiveStoreSharedWorker from '@livestore/adapter-web/shared-worker?sharedworker';

// Store context for accessing the LiveStore instance
const StoreContext = createContext<Store<typeof schema> | null>(null);

/**
 * Hook to access the LiveStore instance
 * Must be used within a LiveStoreProvider
 */
export function useStore(): Store<typeof schema> {
  const store = useContext(StoreContext);
  if (!store) {
    throw new Error('useStore must be used within a LiveStoreProvider');
  }
  return store;
}

interface LiveStoreProviderProps {
  children: JSX.Element;
  fallback?: JSX.Element;
  /** Store ID for multi-tenancy/isolation. Defaults to 'agent-harbor' */
  storeId?: string;
}

/**
 * Provider component that initializes LiveStore with the web adapter.
 * Handles OPFS persistence and WebSocket sync. Supports devtools.
 */
export function LiveStoreProvider(props: LiveStoreProviderProps) {
  const [store, setStore] = createSignal<Store<typeof schema> | null>(null);
  const [error, setError] = createSignal<Error | null>(null);
  const [_bootStatus, setBootStatus] = createSignal<string>('loading');

  createEffect(() => {
    let mounted = true;
    let storeInstance: Store<typeof schema> | null = null;

    const initStore = async () => {
      try {
        // Create the web adapter with OPFS persistence
        // This enables SharedWorker support which is required for devtools
        // https://docs.livestore.dev/reference/adapters/web/
        const adapter = makePersistedAdapter({
          worker: LiveStoreWorker,
          sharedWorker: LiveStoreSharedWorker,
          storage: { type: 'opfs' },
        });

        // Create the store instance
        storeInstance = await createStorePromise({
          schema,
          adapter,
          storeId: props.storeId ?? 'agent-harbor',
          onBootStatus: status => {
            if (mounted) {
              setBootStatus(status.stage);
            }
          },
        });

        if (mounted) {
          setStore(storeInstance);
        }
      } catch (err) {
        console.error('[LiveStoreProvider] Failed to initialize store:', err);
        if (mounted) {
          setError(err instanceof Error ? err : new Error(String(err)));
        }
      }
    };

    void initStore();

    onCleanup(() => {
      mounted = false;
      // Store cleanup is handled by LiveStore internally
    });
  });

  // Show error state
  if (error()) {
    return (
      <div class="flex h-screen items-center justify-center bg-red-50">
        <div class="max-w-md rounded-lg bg-white p-6 shadow-lg">
          <h2 class="mb-2 text-lg font-semibold text-red-600">Failed to Initialize Store</h2>
          <p class="text-sm text-gray-600">{error()?.message}</p>
          <button
            class="mt-4 rounded bg-red-600 px-4 py-2 text-sm text-white hover:bg-red-700"
            onClick={() => window.location.reload()}
          >
            Reload Page
          </button>
        </div>
      </div>
    );
  }

  return (
    <Show when={store()} fallback={props.fallback}>
      <StoreContext.Provider value={store()!}>{props.children}</StoreContext.Provider>
    </Show>
  );
}
