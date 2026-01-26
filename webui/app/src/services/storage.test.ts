/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect } from 'vitest';
import { Effect } from 'effect';
import { Storage, TestStorage, getJSON, setJSON } from './storage';

describe('Storage Service', () => {
  describe('test_storage_persists_drafts', () => {
    it('should store and retrieve string values', async () => {
      const testLayer = TestStorage();

      const program = Effect.gen(function* () {
        const storage = yield* Storage;

        // Store a value
        yield* storage.setItem('draft-1', 'Hello, World!');

        // Retrieve the value
        const value = yield* storage.getItem('draft-1');

        return value;
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));
      expect(result).toBe('Hello, World!');
    });

    it('should return null for non-existent keys', async () => {
      const testLayer = TestStorage();

      const program = Effect.gen(function* () {
        const storage = yield* Storage;
        return yield* storage.getItem('non-existent');
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));
      expect(result).toBeNull();
    });

    it('should remove items correctly', async () => {
      const testLayer = TestStorage();

      const program = Effect.gen(function* () {
        const storage = yield* Storage;

        // Store a value
        yield* storage.setItem('draft-1', 'Test value');

        // Verify it exists
        let value = yield* storage.getItem('draft-1');
        expect(value).toBe('Test value');

        // Remove it
        yield* storage.removeItem('draft-1');

        // Verify it's gone
        value = yield* storage.getItem('draft-1');
        return value;
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));
      expect(result).toBeNull();
    });

    it('should clear all items', async () => {
      const testLayer = TestStorage();

      const program = Effect.gen(function* () {
        const storage = yield* Storage;

        // Store multiple values
        yield* storage.setItem('draft-1', 'Value 1');
        yield* storage.setItem('draft-2', 'Value 2');
        yield* storage.setItem('draft-3', 'Value 3');

        // Verify they exist
        let keys = yield* storage.keys();
        expect(keys).toHaveLength(3);

        // Clear storage
        yield* storage.clear();

        // Verify everything is gone
        keys = yield* storage.keys();
        return keys;
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));
      expect(result).toHaveLength(0);
    });

    it('should list all keys', async () => {
      const testLayer = TestStorage();

      const program = Effect.gen(function* () {
        const storage = yield* Storage;

        // Store multiple values
        yield* storage.setItem('draft-1', 'Value 1');
        yield* storage.setItem('draft-2', 'Value 2');
        yield* storage.setItem('session-1', 'Session data');

        // Get all keys
        return yield* storage.keys();
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));
      expect(result).toHaveLength(3);
      expect(result.sort()).toEqual(['draft-1', 'draft-2', 'session-1']);
    });

    it('should update existing values', async () => {
      const testLayer = TestStorage();

      const program = Effect.gen(function* () {
        const storage = yield* Storage;

        // Store initial value
        yield* storage.setItem('draft-1', 'Initial value');

        // Update the value
        yield* storage.setItem('draft-1', 'Updated value');

        // Retrieve the updated value
        return yield* storage.getItem('draft-1');
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));
      expect(result).toBe('Updated value');
    });

    it('should store and retrieve JSON objects', async () => {
      const testLayer = TestStorage();

      type DraftData = {
        id: string;
        prompt: string;
        createdAt: string;
      };

      const draftData: DraftData = {
        id: 'draft-1',
        prompt: 'Fix the bug in main.ts',
        createdAt: '2025-01-01T00:00:00Z',
      };

      const program = Effect.gen(function* () {
        // Store JSON object
        yield* setJSON('draft-1', draftData);

        // Retrieve JSON object
        const retrieved = yield* getJSON<DraftData>('draft-1');

        return retrieved;
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));
      expect(result).toEqual(draftData);
    });

    it('should return null for non-existent JSON keys', async () => {
      const testLayer = TestStorage();

      const program = Effect.gen(function* () {
        return yield* getJSON<{ id: string }>('non-existent');
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));
      expect(result).toBeNull();
    });

    it('should handle complex nested objects', async () => {
      const testLayer = TestStorage();

      type ComplexData = {
        id: string;
        config: {
          agents: Array<{ type: string; version: string }>;
          repo: { url: string; branch: string };
        };
        metadata: {
          tags: string[];
          priority: number;
        };
      };

      const complexData: ComplexData = {
        id: 'draft-1',
        config: {
          agents: [
            { type: 'claude-code', version: 'latest' },
            { type: 'deepseek', version: 'v2' },
          ],
          repo: {
            url: 'https://github.com/example/repo',
            branch: 'main',
          },
        },
        metadata: {
          tags: ['urgent', 'bug-fix'],
          priority: 1,
        },
      };

      const program = Effect.gen(function* () {
        // Store complex object
        yield* setJSON('draft-complex', complexData);

        // Retrieve it
        const retrieved = yield* getJSON<ComplexData>('draft-complex');

        return retrieved;
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));
      expect(result).toEqual(complexData);
    });

    it('should fail gracefully on invalid JSON', async () => {
      const testLayer = TestStorage();

      const program = Effect.gen(function* () {
        const storage = yield* Storage;

        // Store invalid JSON string directly
        yield* storage.setItem('invalid-json', '{this is not valid JSON}');

        // Try to parse it
        return yield* getJSON('invalid-json');
      });

      await expect(Effect.runPromise(Effect.provide(program, testLayer))).rejects.toThrow(
        'Failed to parse JSON from storage',
      );
    });

    it('should support storing multiple draft versions', async () => {
      const testLayer = TestStorage();

      type DraftVersion = {
        id: string;
        version: number;
        prompt: string;
      };

      const program = Effect.gen(function* () {
        const _storage = yield* Storage;

        // Store multiple versions of the same draft
        yield* setJSON<DraftVersion>('draft-1-v1', {
          id: 'draft-1',
          version: 1,
          prompt: 'Original prompt',
        });
        yield* setJSON<DraftVersion>('draft-1-v2', {
          id: 'draft-1',
          version: 2,
          prompt: 'Updated prompt',
        });
        yield* setJSON<DraftVersion>('draft-1-v3', {
          id: 'draft-1',
          version: 3,
          prompt: 'Final prompt',
        });

        // Retrieve all versions
        const v1 = yield* getJSON<DraftVersion>('draft-1-v1');
        const v2 = yield* getJSON<DraftVersion>('draft-1-v2');
        const v3 = yield* getJSON<DraftVersion>('draft-1-v3');

        return [v1, v2, v3];
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));

      expect(result[0]?.prompt).toBe('Original prompt');
      expect(result[1]?.prompt).toBe('Updated prompt');
      expect(result[2]?.prompt).toBe('Final prompt');
    });
  });
});
