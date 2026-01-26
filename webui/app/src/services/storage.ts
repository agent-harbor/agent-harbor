/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Context, Effect, Layer } from 'effect';

/**
 * Storage service interface for persisting data.
 * Provides Effect-based API for local storage operations with dependency injection.
 * Abstracts localStorage for testability.
 */
// eslint-disable-next-line @typescript-eslint/no-unsafe-declaration-merging
export interface Storage {
  /**
   * Gets an item from storage.
   *
   * @param key - Storage key
   * @returns Effect that yields the stored value or null if not found
   */
  readonly getItem: (key: string) => Effect.Effect<string | null, Error>;

  /**
   * Sets an item in storage.
   *
   * @param key - Storage key
   * @param value - Value to store
   * @returns Effect that completes when the value is stored
   */
  readonly setItem: (key: string, value: string) => Effect.Effect<void, Error>;

  /**
   * Removes an item from storage.
   *
   * @param key - Storage key
   * @returns Effect that completes when the item is removed
   */
  readonly removeItem: (key: string) => Effect.Effect<void, Error>;

  /**
   * Clears all items from storage.
   *
   * @returns Effect that completes when storage is cleared
   */
  readonly clear: () => Effect.Effect<void, Error>;

  /**
   * Gets all keys in storage.
   *
   * @returns Effect that yields array of all storage keys
   */
  readonly keys: () => Effect.Effect<string[], Error>;
}

/**
 * Storage service context tag for dependency injection.
 */
// eslint-disable-next-line @typescript-eslint/no-unsafe-declaration-merging
export class Storage extends Context.Tag('Storage')<Storage, Storage>() {}

/**
 * LiveStorage implementation that uses browser localStorage.
 * This is the production implementation used in the application.
 */
const LiveStorageImpl = {
  getItem: (key: string) =>
    Effect.try({
      try: () => {
        if (typeof window === 'undefined') {
          return null; // SSR environment - no localStorage
        }
        return window.localStorage.getItem(key);
      },
      catch: (error) => new Error(`Failed to get item from storage: ${error}`),
    }),

  setItem: (key: string, value: string) =>
    Effect.try({
      try: () => {
        if (typeof window === 'undefined') {
          throw new Error('localStorage not available in SSR environment');
        }
        window.localStorage.setItem(key, value);
      },
      catch: (error) => new Error(`Failed to set item in storage: ${error}`),
    }),

  removeItem: (key: string) =>
    Effect.try({
      try: () => {
        if (typeof window === 'undefined') {
          throw new Error('localStorage not available in SSR environment');
        }
        window.localStorage.removeItem(key);
      },
      catch: (error) => new Error(`Failed to remove item from storage: ${error}`),
    }),

  clear: () =>
    Effect.try({
      try: () => {
        if (typeof window === 'undefined') {
          throw new Error('localStorage not available in SSR environment');
        }
        window.localStorage.clear();
      },
      catch: (error) => new Error(`Failed to clear storage: ${error}`),
    }),

  keys: () =>
    Effect.try({
      try: () => {
        if (typeof window === 'undefined') {
          return [];
        }
        return Object.keys(window.localStorage);
      },
      catch: (error) => new Error(`Failed to get storage keys: ${error}`),
    }),
};

/**
 * Live Storage Layer for production use.
 * Uses real browser localStorage.
 */
export const LiveStorage: Layer.Layer<Storage> = Layer.succeed(Storage, LiveStorageImpl as any);

/**
 * In-memory storage implementation for testing.
 * Simulates localStorage behavior without relying on browser APIs.
 */
class InMemoryStorage {
  private store = new Map<string, string>();

  getItem = (key: string): Effect.Effect<string | null, Error> =>
    Effect.succeed(this.store.get(key) ?? null);

  setItem = (key: string, value: string): Effect.Effect<void, Error> =>
    Effect.sync(() => {
      this.store.set(key, value);
    });

  removeItem = (key: string): Effect.Effect<void, Error> =>
    Effect.sync(() => {
      this.store.delete(key);
    });

  clear = (): Effect.Effect<void, Error> =>
    Effect.sync(() => {
      this.store.clear();
    });

  keys = (): Effect.Effect<string[], Error> => Effect.succeed(Array.from(this.store.keys()));

  // Helper method for testing - not part of the Storage interface
  getSize(): number {
    return this.store.size;
  }
}

/**
 * Test Storage Layer for deterministic testing.
 * Uses in-memory storage instead of browser localStorage.
 *
 * @returns Layer providing an in-memory Storage implementation
 */
export function TestStorage(): Layer.Layer<Storage> {
  const impl = new InMemoryStorage();
  return Layer.succeed(Storage, impl as any);
}

/**
 * Helper functions for working with typed storage.
 */

/**
 * Gets and parses a JSON value from storage.
 *
 * @param key - Storage key
 * @returns Effect that yields the parsed value or null if not found
 */
export const getJSON = <T>(key: string): Effect.Effect<T | null, Error, Storage> =>
  Effect.gen(function* () {
    const storage = yield* Storage;
    const value = yield* storage.getItem(key);

    if (value === null) {
      return null;
    }

    return yield* Effect.try({
      try: () => JSON.parse(value) as T,
      catch: (error) => new Error(`Failed to parse JSON from storage: ${error}`),
    });
  });

/**
 * Serializes and stores a JSON value.
 *
 * @param key - Storage key
 * @param value - Value to serialize and store
 * @returns Effect that completes when the value is stored
 */
export const setJSON = <T>(key: string, value: T): Effect.Effect<void, Error, Storage> =>
  Effect.gen(function* () {
    const storage = yield* Storage;
    const serialized = yield* Effect.try({
      try: () => JSON.stringify(value),
      catch: (error) => new Error(`Failed to serialize JSON: ${error}`),
    });

    return yield* storage.setItem(key, serialized);
  });
