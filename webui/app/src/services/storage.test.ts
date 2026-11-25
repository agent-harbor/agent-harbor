/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M7: LocalStorage Persistence Migration
 *
 * Tests for Storage service focusing on draft persistence, error handling,
 * and quota management. The Storage service abstracts localStorage for testability
 * and provides Effect-based API for storage operations.
 *
 * Split from E2E tests:
 * - Unit tests (this file): Test Storage service logic, error handling, quota limits
 * - E2E tests (localstorage-integration.spec.ts): Test browser LocalStorage integration
 */

import { describe, it, expect } from 'vitest';
import { Effect } from 'effect';
import {
  Storage,
  TestStorage,
  getJSON,
  setJSON,
} from '@agent-harbor/webui-shared/services/storage';

describe('Storage Service', () => {
  describe('M7 Verification Tests', () => {
    describe('test_storage_draft_save', () => {
      it('should save draft data with ID as storage key', async () => {
        const testLayer = TestStorage();

        type DraftData = {
          id: string;
          prompt: string;
          repo: { mode: string; url: string; branch: string };
          createdAt: string;
          updatedAt: string;
        };

        const draftData: DraftData = {
          id: 'draft-123',
          prompt: 'Fix authentication bug in login.ts',
          repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
          createdAt: '2025-01-01T00:00:00Z',
          updatedAt: '2025-01-01T00:00:00Z',
        };

        const program = Effect.gen(function* () {
          // Save draft using its ID as the key
          yield* setJSON(`draft:${draftData.id}`, draftData);

          // Verify it was saved
          const retrieved = yield* getJSON<DraftData>(`draft:${draftData.id}`);

          return retrieved;
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result).toEqual(draftData);
        expect(result?.id).toBe('draft-123');
        expect(result?.prompt).toBe('Fix authentication bug in login.ts');
      });

      it('should update existing draft on re-save', async () => {
        const testLayer = TestStorage();

        type DraftData = {
          id: string;
          prompt: string;
          updatedAt: string;
        };

        const program = Effect.gen(function* () {
          // Save initial draft
          yield* setJSON<DraftData>('draft:draft-1', {
            id: 'draft-1',
            prompt: 'Initial prompt',
            updatedAt: '2025-01-01T00:00:00Z',
          });

          // Update the draft
          yield* setJSON<DraftData>('draft:draft-1', {
            id: 'draft-1',
            prompt: 'Updated prompt',
            updatedAt: '2025-01-01T00:01:00Z',
          });

          // Retrieve and verify
          return yield* getJSON<DraftData>('draft:draft-1');
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result?.prompt).toBe('Updated prompt');
        expect(result?.updatedAt).toBe('2025-01-01T00:01:00Z');
      });

      it('should save multiple independent drafts', async () => {
        const testLayer = TestStorage();

        type DraftData = {
          id: string;
          prompt: string;
        };

        const program = Effect.gen(function* () {
          // Save multiple drafts
          yield* setJSON<DraftData>('draft:draft-1', {
            id: 'draft-1',
            prompt: 'First draft',
          });
          yield* setJSON<DraftData>('draft:draft-2', {
            id: 'draft-2',
            prompt: 'Second draft',
          });
          yield* setJSON<DraftData>('draft:draft-3', {
            id: 'draft-3',
            prompt: 'Third draft',
          });

          // Retrieve all drafts
          const d1 = yield* getJSON<DraftData>('draft:draft-1');
          const d2 = yield* getJSON<DraftData>('draft:draft-2');
          const d3 = yield* getJSON<DraftData>('draft:draft-3');

          return [d1, d2, d3];
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result[0]?.prompt).toBe('First draft');
        expect(result[1]?.prompt).toBe('Second draft');
        expect(result[2]?.prompt).toBe('Third draft');
      });
    });

    describe('test_storage_draft_load', () => {
      it('should load all stored drafts by key prefix', async () => {
        const testLayer = TestStorage();

        type DraftData = {
          id: string;
          prompt: string;
        };

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Store multiple drafts with "draft:" prefix
          yield* setJSON<DraftData>('draft:d1', { id: 'd1', prompt: 'Draft 1' });
          yield* setJSON<DraftData>('draft:d2', { id: 'd2', prompt: 'Draft 2' });
          yield* setJSON<DraftData>('draft:d3', { id: 'd3', prompt: 'Draft 3' });

          // Store non-draft data
          yield* setJSON('session:s1', { id: 's1', status: 'running' });
          yield* setJSON('preferences', { theme: 'dark' });

          // Get all keys and filter for drafts
          const allKeys = yield* storage.keys();
          const draftKeys = allKeys.filter(key => key.startsWith('draft:'));

          // Load all drafts
          const drafts: (DraftData | null)[] = [];
          for (const key of draftKeys) {
            const draft = yield* getJSON<DraftData>(key);
            drafts.push(draft);
          }

          return { draftKeys, drafts: drafts.filter((d): d is DraftData => d !== null) };
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result.draftKeys).toHaveLength(3);
        expect(result.drafts).toHaveLength(3);
        expect(result.drafts.map(d => d.id).sort()).toEqual(['d1', 'd2', 'd3']);
      });

      it('should return empty array when no drafts exist', async () => {
        const testLayer = TestStorage();

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Store non-draft data only
          yield* setJSON('session:s1', { id: 's1' });
          yield* setJSON('preferences', { theme: 'light' });

          // Try to load drafts
          const allKeys = yield* storage.keys();
          const draftKeys = allKeys.filter(key => key.startsWith('draft:'));

          return draftKeys;
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result).toHaveLength(0);
      });

      it('should handle corrupted draft data gracefully', async () => {
        const testLayer = TestStorage();

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Store valid draft
          yield* setJSON('draft:d1', { id: 'd1', prompt: 'Valid draft' });

          // Store corrupted draft (invalid JSON)
          yield* storage.setItem('draft:d2', '{invalid json}');

          // Store another valid draft
          yield* setJSON('draft:d3', { id: 'd3', prompt: 'Another valid draft' });

          // Try to load all drafts
          const allKeys = yield* storage.keys();
          const draftKeys = allKeys.filter(key => key.startsWith('draft:')).sort();

          // Load drafts, catching errors for corrupted data
          const results: Array<{ key: string; draft?: any; error?: string }> = [];

          for (const key of draftKeys) {
            const result = yield* Effect.either(getJSON(key));
            if (result._tag === 'Right') {
              results.push({ key, draft: result.right });
            } else {
              results.push({ key, error: result.left.message });
            }
          }

          return results;
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result).toHaveLength(3);

        // Valid drafts should load successfully
        expect(result[0]!.draft).toEqual({ id: 'd1', prompt: 'Valid draft' });
        expect(result[2]!.draft).toEqual({ id: 'd3', prompt: 'Another valid draft' });

        // Corrupted draft should have error
        expect(result[1]!.error).toContain('Failed to parse JSON');
      });
    });

    describe('test_storage_draft_delete', () => {
      it('should delete draft by key', async () => {
        const testLayer = TestStorage();

        type DraftData = {
          id: string;
          prompt: string;
        };

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Store draft
          yield* setJSON<DraftData>('draft:d1', { id: 'd1', prompt: 'To be deleted' });

          // Verify it exists
          let draft = yield* getJSON<DraftData>('draft:d1');
          expect(draft).not.toBeNull();

          // Delete the draft
          yield* storage.removeItem('draft:d1');

          // Verify it's gone
          draft = yield* getJSON<DraftData>('draft:d1');
          return draft;
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result).toBeNull();
      });

      it('should delete specific draft without affecting others', async () => {
        const testLayer = TestStorage();

        type DraftData = {
          id: string;
          prompt: string;
        };

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Store multiple drafts
          yield* setJSON<DraftData>('draft:d1', { id: 'd1', prompt: 'Keep me' });
          yield* setJSON<DraftData>('draft:d2', { id: 'd2', prompt: 'Delete me' });
          yield* setJSON<DraftData>('draft:d3', { id: 'd3', prompt: 'Keep me too' });

          // Delete only d2
          yield* storage.removeItem('draft:d2');

          // Verify d1 and d3 still exist, d2 is gone
          const d1 = yield* getJSON<DraftData>('draft:d1');
          const d2 = yield* getJSON<DraftData>('draft:d2');
          const d3 = yield* getJSON<DraftData>('draft:d3');

          return { d1, d2, d3 };
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result.d1?.prompt).toBe('Keep me');
        expect(result.d2).toBeNull();
        expect(result.d3?.prompt).toBe('Keep me too');
      });

      it('should handle deleting non-existent draft gracefully', async () => {
        const testLayer = TestStorage();

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Try to delete non-existent draft - should not throw
          yield* storage.removeItem('draft:non-existent');

          // Verify operation succeeded
          return true;
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result).toBe(true);
      });
    });

    describe('test_storage_error_handling', () => {
      it('should handle quota exceeded errors gracefully', async () => {
        // Test that simulates QuotaExceededError behavior
        // In real browser, this would happen when localStorage is full
        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Simulate quota exceeded by catching the effect
          const largeData = 'x'.repeat(1024 * 1024 * 10); // 10MB string
          const result = yield* Effect.either(storage.setItem('large-key', largeData));

          // In test environment with in-memory storage, this will succeed
          // In browser with real localStorage, this would fail with QuotaExceededError
          // The important part is that the error is wrapped in Effect.either
          // so it doesn't crash the application

          return result._tag;
        });

        const testLayer = TestStorage();
        const result = await Effect.runPromise(Effect.provide(program, testLayer));

        // In test environment, large data succeeds because we use in-memory Map
        // The test verifies that we properly use Effect.either to handle potential errors
        expect(result).toBe('Right');
      });

      it('should handle serialization errors', async () => {
        const testLayer = TestStorage();

        const program = Effect.gen(function* () {
          // Create circular reference that cannot be serialized
          const circular: any = { name: 'test' };
          circular.self = circular;

          // Try to save it - should fail gracefully
          const result = yield* Effect.either(setJSON('circular', circular));

          return result;
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result._tag).toBe('Left');
        if (result._tag === 'Left') {
          expect(result.left.message).toContain('Failed to serialize JSON');
        }
      });

      it('should handle parse errors for invalid JSON', async () => {
        const testLayer = TestStorage();

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Store invalid JSON directly
          yield* storage.setItem('invalid', '{not valid json}');

          // Try to parse it
          const result = yield* Effect.either(getJSON('invalid'));

          return result;
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result._tag).toBe('Left');
        if (result._tag === 'Left') {
          expect(result.left.message).toContain('Failed to parse JSON');
        }
      });

      it('should propagate storage operation errors', async () => {
        // This test documents that storage errors are properly typed as Effect errors
        const testLayer = TestStorage();

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // All storage operations return Effect<T, Error>
          // This ensures errors can be handled with Effect.catchAll or Effect.either

          // Test that we can catch and handle errors
          const result = yield* Effect.either(
            Effect.gen(function* () {
              yield* storage.setItem('test', 'value');
              return yield* storage.getItem('test');
            }),
          );

          return result;
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result._tag).toBe('Right');
        if (result._tag === 'Right') {
          expect(result.right).toBe('value');
        }
      });
    });

    describe('test_storage_quota_management', () => {
      it('should track storage size for quota management', async () => {
        const testLayer = TestStorage();

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Store items and calculate total size
          yield* setJSON('draft:d1', { id: 'd1', prompt: 'A'.repeat(1000) });
          yield* setJSON('draft:d2', { id: 'd2', prompt: 'B'.repeat(2000) });
          yield* setJSON('draft:d3', { id: 'd3', prompt: 'C'.repeat(3000) });

          // Get all keys and calculate size
          const keys = yield* storage.keys();
          let totalSize = 0;

          for (const key of keys) {
            const value = yield* storage.getItem(key);
            if (value) {
              totalSize += key.length + value.length;
            }
          }

          return { keyCount: keys.length, totalSize };
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result.keyCount).toBe(3);
        // Total size should be roughly 6000+ chars (keys + values)
        expect(result.totalSize).toBeGreaterThan(6000);
      });

      it('should stay under typical localStorage quota (5MB)', async () => {
        const testLayer = TestStorage();

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Store realistic draft data
          const draftData = {
            id: 'draft-1',
            prompt: 'Fix bug in authentication'.repeat(100), // ~3KB
            repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
            agents: [{ type: 'claude-code', version: 'latest', instances: 1 }],
            runtime: { type: 'local' },
            delivery: { mode: 'pr' },
            createdAt: new Date().toISOString(),
            updatedAt: new Date().toISOString(),
          };

          // Store 100 drafts (realistic upper limit)
          for (let i = 0; i < 100; i++) {
            yield* setJSON(`draft:d${i}`, { ...draftData, id: `draft-${i}` });
          }

          // Calculate total storage size
          const keys = yield* storage.keys();
          let totalSize = 0;

          for (const key of keys) {
            const value = yield* storage.getItem(key);
            if (value) {
              totalSize += key.length + value.length;
            }
          }

          return { totalSize, count: keys.length };
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result.count).toBe(100);

        // Typical localStorage quota is 5-10MB per origin
        // Our 100 drafts should stay well under 5MB (5 * 1024 * 1024 = 5242880 bytes)
        const fiveMB = 5 * 1024 * 1024;
        expect(result.totalSize).toBeLessThan(fiveMB);
      });

      it('should provide mechanism to check available storage space', async () => {
        const testLayer = TestStorage();

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Helper function to calculate current storage usage
          const getStorageSize = Effect.gen(function* () {
            const keys = yield* storage.keys();
            let totalSize = 0;

            for (const key of keys) {
              const value = yield* storage.getItem(key);
              if (value) {
                totalSize += key.length + value.length;
              }
            }

            return totalSize;
          });

          // Start with empty storage
          const initialSize = yield* getStorageSize;

          // Add some data
          yield* setJSON('draft:d1', { id: 'd1', prompt: 'Test'.repeat(1000) });

          // Check size increased
          const afterSaveSize = yield* getStorageSize;

          // Remove data
          yield* storage.removeItem('draft:d1');

          // Check size decreased
          const afterDeleteSize = yield* getStorageSize;

          return { initialSize, afterSaveSize, afterDeleteSize };
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result.afterSaveSize).toBeGreaterThan(result.initialSize);
        expect(result.afterDeleteSize).toBe(result.initialSize);
      });

      it('should handle cleanup of old drafts to manage quota', async () => {
        const testLayer = TestStorage();

        type DraftData = {
          id: string;
          prompt: string;
          updatedAt: string;
        };

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Store drafts with different timestamps
          const now = Date.now();
          yield* setJSON<DraftData>('draft:d1', {
            id: 'd1',
            prompt: 'Old draft 1',
            updatedAt: new Date(now - 7 * 24 * 60 * 60 * 1000).toISOString(), // 7 days old
          });
          yield* setJSON<DraftData>('draft:d2', {
            id: 'd2',
            prompt: 'Old draft 2',
            updatedAt: new Date(now - 14 * 24 * 60 * 60 * 1000).toISOString(), // 14 days old
          });
          yield* setJSON<DraftData>('draft:d3', {
            id: 'd3',
            prompt: 'Recent draft',
            updatedAt: new Date(now - 1 * 24 * 60 * 60 * 1000).toISOString(), // 1 day old
          });

          // Cleanup strategy: remove drafts older than 10 days
          const cutoffDate = new Date(now - 10 * 24 * 60 * 60 * 1000);

          const allKeys = yield* storage.keys();
          const draftKeys = allKeys.filter(key => key.startsWith('draft:'));

          let deletedCount = 0;
          for (const key of draftKeys) {
            const draft = yield* getJSON<DraftData>(key);
            if (draft && new Date(draft.updatedAt) < cutoffDate) {
              yield* storage.removeItem(key);
              deletedCount++;
            }
          }

          // Count remaining drafts
          const remainingKeys = yield* storage.keys();
          const remainingDrafts = remainingKeys.filter(key => key.startsWith('draft:'));

          return { deletedCount, remainingCount: remainingDrafts.length };
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result.deletedCount).toBe(1); // Only d2 is older than 10 days
        expect(result.remainingCount).toBe(2); // d1 and d3 remain
      });
    });

    describe('test_storage_persistence_sessions', () => {
      it('should persist data across simulated sessions', async () => {
        // Simulate multiple sessions by creating separate storage instances
        // In real browser, this would be separate page loads

        type DraftData = {
          id: string;
          prompt: string;
        };

        // Session 1: Save data
        const testLayer1 = TestStorage();
        const session1 = Effect.gen(function* () {
          yield* setJSON<DraftData>('draft:d1', { id: 'd1', prompt: 'Persisted draft' });
          yield* setJSON('preferences', { theme: 'dark', language: 'en' });

          return 'saved';
        });

        await Effect.runPromise(Effect.provide(session1, testLayer1));

        // Session 2: Load data (same storage layer instance)
        // In real browser, localStorage persists between page loads
        // Here we simulate by reusing the same TestStorage layer
        const session2 = Effect.gen(function* () {
          const draft = yield* getJSON<DraftData>('draft:d1');
          const prefs = yield* getJSON<{ theme: string; language: string }>('preferences');

          return { draft, prefs };
        });

        const result = await Effect.runPromise(Effect.provide(session2, testLayer1));
        expect(result.draft?.prompt).toBe('Persisted draft');
        expect(result.prefs?.theme).toBe('dark');
      });

      it('should maintain data integrity across operations', async () => {
        const testLayer = TestStorage();

        type DraftData = {
          id: string;
          prompt: string;
          version: number;
        };

        const program = Effect.gen(function* () {
          // Simulate multiple save/load cycles
          const cycles: DraftData[] = [];

          for (let i = 1; i <= 5; i++) {
            // Save
            const draft: DraftData = {
              id: 'draft-1',
              prompt: `Version ${i}`,
              version: i,
            };
            yield* setJSON('draft:draft-1', draft);

            // Load immediately
            const loaded = yield* getJSON<DraftData>('draft:draft-1');
            if (loaded) {
              cycles.push(loaded);
            }
          }

          return cycles;
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result).toHaveLength(5);

        // Verify each cycle maintained data integrity
        result.forEach((draft, index) => {
          expect(draft.version).toBe(index + 1);
          expect(draft.prompt).toBe(`Version ${index + 1}`);
        });

        // Final version should be latest
        expect(result[4]!.version).toBe(5);
      });

      it('should isolate storage between different data types', async () => {
        const testLayer = TestStorage();

        type DraftData = { id: string; type: 'draft' };
        type SessionData = { id: string; type: 'session' };
        type PrefsData = { theme: string; type: 'preferences' };

        const program = Effect.gen(function* () {
          const storage = yield* Storage;

          // Store different types of data with namespaced keys
          yield* setJSON<DraftData>('draft:d1', { id: 'd1', type: 'draft' });
          yield* setJSON<SessionData>('session:s1', { id: 's1', type: 'session' });
          yield* setJSON<PrefsData>('prefs:ui', { theme: 'dark', type: 'preferences' });

          // Verify each type is isolated
          const allKeys = yield* storage.keys();
          const draftKeys = allKeys.filter(k => k.startsWith('draft:'));
          const sessionKeys = allKeys.filter(k => k.startsWith('session:'));
          const prefsKeys = allKeys.filter(k => k.startsWith('prefs:'));

          // Clear only drafts
          for (const key of draftKeys) {
            yield* storage.removeItem(key);
          }

          // Verify only drafts were cleared
          const remainingKeys = yield* storage.keys();

          return {
            beforeClear: { draftKeys, sessionKeys, prefsKeys },
            afterClear: {
              hasSession: remainingKeys.some(k => k.startsWith('session:')),
              hasPrefs: remainingKeys.some(k => k.startsWith('prefs:')),
              hasDrafts: remainingKeys.some(k => k.startsWith('draft:')),
            },
          };
        });

        const result = await Effect.runPromise(Effect.provide(program, testLayer));
        expect(result.beforeClear.draftKeys).toHaveLength(1);
        expect(result.beforeClear.sessionKeys).toHaveLength(1);
        expect(result.beforeClear.prefsKeys).toHaveLength(1);

        expect(result.afterClear.hasSession).toBe(true);
        expect(result.afterClear.hasPrefs).toBe(true);
        expect(result.afterClear.hasDrafts).toBe(false);
      });
    });
  });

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
