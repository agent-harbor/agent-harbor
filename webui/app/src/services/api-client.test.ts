/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect, vi } from 'vitest';
import { Effect } from 'effect';
import { ApiClient, TestApiClient } from './api-client';
import type { CreateTaskResponse } from '~/lib/api';

describe('ApiClient Service', () => {
  describe('test_api_client_wraps_fetch', () => {
    it('should wrap REST client createTask method correctly', async () => {
      const mockResponse: CreateTaskResponse = {
        task_id: 'task-1',
        session_ids: ['session-123'],
        status: 'queued',
        links: {
          self: '/api/v1/tasks/task-1',
          events: '/api/v1/tasks/task-1/events',
          logs: '/api/v1/tasks/task-1/logs',
        },
      };

      const mockClient = {
        createTask: vi.fn().mockResolvedValue(mockResponse),
      };

      const testLayer = TestApiClient(mockClient);

      const program = Effect.gen(function* () {
        const client = yield* ApiClient;
        return yield* client.createTask({
          prompt: 'Fix the bug',
          repo: { mode: 'git', url: 'https://github.com/example/repo', branch: 'main' },
          agents: [{ type: 'claude-code', version: 'latest' }],
          runtime: { type: 'local' },
          delivery: { mode: 'pr' },
          output: { format: 'stream-json', flavor: 'ah' },
        });
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));

      expect(result).toEqual(mockResponse);
      expect(mockClient.createTask).toHaveBeenCalledTimes(1);
      expect(mockClient.createTask).toHaveBeenCalledWith({
        prompt: 'Fix the bug',
        repo: { mode: 'git', url: 'https://github.com/example/repo', branch: 'main' },
        agents: [{ type: 'claude-code', version: 'latest' }],
        runtime: { type: 'local' },
        delivery: { mode: 'pr' },
        output: { format: 'stream-json', flavor: 'ah' },
      });
    });

    it('should wrap REST client listSessions method correctly', async () => {
      const mockSessions = [
        {
          id: 'session-1',
          status: 'running' as const,
          createdAt: '2025-01-01T00:00:00Z',
          updatedAt: '2025-01-01T00:00:00Z',
          recent_events: [],
        },
      ];

      const mockClient = {
        listSessions: vi.fn().mockResolvedValue({
          items: mockSessions,
          pagination: { page: 1, perPage: 10, total: 1, totalPages: 1 },
        }),
      };

      const testLayer = TestApiClient(mockClient);

      const program = Effect.gen(function* () {
        const client = yield* ApiClient;
        return yield* client.listSessions({ status: 'running' });
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));

      expect(result.items).toEqual(mockSessions);
      expect(mockClient.listSessions).toHaveBeenCalledWith({ status: 'running' });
    });

    it('should wrap REST client getSession method correctly', async () => {
      const mockSession = {
        id: 'session-123',
        status: 'completed' as const,
        createdAt: '2025-01-01T00:00:00Z',
        updatedAt: '2025-01-01T00:01:00Z',
        recent_events: [],
      };

      const mockClient = {
        getSession: vi.fn().mockResolvedValue(mockSession),
      };

      const testLayer = TestApiClient(mockClient);

      const program = Effect.gen(function* () {
        const client = yield* ApiClient;
        return yield* client.getSession('session-123');
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));

      expect(result).toEqual(mockSession);
      expect(mockClient.getSession).toHaveBeenCalledWith('session-123');
    });

    it('should wrap REST client promptSession method correctly', async () => {
      const mockResponse = {
        sessionId: 'leaf-session-1',
        accepted: true,
      };

      const mockClient = {
        promptSession: vi.fn().mockResolvedValue(mockResponse),
      };

      const testLayer = TestApiClient(mockClient);

      const program = Effect.gen(function* () {
        const client = yield* ApiClient;
        return yield* client.promptSession('leaf-session-1', 'continue from the selected leaf');
      });

      const result = await Effect.runPromise(Effect.provide(program, testLayer));

      expect(result).toEqual(mockResponse);
      expect(mockClient.promptSession).toHaveBeenCalledWith(
        'leaf-session-1',
        'continue from the selected leaf',
      );
    });

    it('should wrap REST client draft methods correctly', async () => {
      const mockDraft = {
        id: 'draft-1',
        prompt: 'Test prompt',
        repo: { mode: 'git' as const, url: 'https://github.com/example/repo', branch: 'main' },
        agents: [{ type: 'claude-code', version: 'latest', instances: 1 }],
        runtime: { type: 'local' as const },
        delivery: { mode: 'pr' as const },
        createdAt: '2025-01-01T00:00:00Z',
        updatedAt: '2025-01-01T00:00:00Z',
      };

      const mockClient = {
        createDraft: vi.fn().mockResolvedValue(mockDraft),
        updateDraft: vi.fn().mockResolvedValue({ ...mockDraft, prompt: 'Updated prompt' }),
        listDrafts: vi.fn().mockResolvedValue({ items: [mockDraft] }),
      };

      const testLayer = TestApiClient(mockClient);

      // Test createDraft
      const createProgram = Effect.gen(function* () {
        const client = yield* ApiClient;
        return yield* client.createDraft({
          prompt: 'Test prompt',
          repo: { mode: 'git', url: 'https://github.com/example/repo', branch: 'main' },
          agents: [{ type: 'claude-code', version: 'latest', instances: 1 }],
          runtime: { type: 'local' },
          delivery: { mode: 'pr' },
        });
      });

      const created = await Effect.runPromise(Effect.provide(createProgram, testLayer));
      expect(created).toEqual(mockDraft);
      expect(mockClient.createDraft).toHaveBeenCalledTimes(1);

      // Test updateDraft
      const updateProgram = Effect.gen(function* () {
        const client = yield* ApiClient;
        return yield* client.updateDraft('draft-1', { prompt: 'Updated prompt' });
      });

      const updated = await Effect.runPromise(Effect.provide(updateProgram, testLayer));
      expect(updated.prompt).toBe('Updated prompt');
      expect(mockClient.updateDraft).toHaveBeenCalledWith('draft-1', { prompt: 'Updated prompt' });

      // Test listDrafts
      const listProgram = Effect.gen(function* () {
        const client = yield* ApiClient;
        return yield* client.listDrafts();
      });

      const list = await Effect.runPromise(Effect.provide(listProgram, testLayer));
      expect(list).toEqual({ items: [mockDraft] });
    });

    it('should handle errors from REST client', async () => {
      const mockError = new Error('Network error');

      const mockClient = {
        getSession: vi.fn().mockRejectedValue(mockError),
      };

      const testLayer = TestApiClient(mockClient);

      const program = Effect.gen(function* () {
        const client = yield* ApiClient;
        return yield* client.getSession('session-123');
      });

      await expect(Effect.runPromise(Effect.provide(program, testLayer))).rejects.toThrow(
        'Network error',
      );
    });

    it('should provide access to underlying client via getClient', async () => {
      const mockClient = {
        getBaseUrl: vi.fn().mockReturnValue('http://localhost:3001/api/v1'),
      };

      const testLayer = TestApiClient(mockClient);

      const program = Effect.gen(function* () {
        const client = yield* ApiClient;
        const restClient = yield* client.getClient();
        return restClient.getBaseUrl();
      });

      const baseUrl = await Effect.runPromise(Effect.provide(program, testLayer));
      expect(baseUrl).toBe('http://localhost:3001/api/v1');
    });

    it('should throw for unimplemented mock methods', async () => {
      const mockClient = {
        // Only implement createTask, leave others unimplemented
        createTask: vi.fn().mockResolvedValue({ session_ids: ['session-1'] }),
      };

      const testLayer = TestApiClient(mockClient);

      const program = Effect.gen(function* () {
        const client = yield* ApiClient;
        // Try to call an unimplemented method
        return yield* client.listSessions();
      });

      await expect(Effect.runPromise(Effect.provide(program, testLayer))).rejects.toThrow(
        'Mock REST client method listSessions not implemented',
      );
    });
  });
});
