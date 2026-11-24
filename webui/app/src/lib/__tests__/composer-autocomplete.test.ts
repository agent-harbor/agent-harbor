/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The composer's REST completion service (specs/WebUI-PRD.md WAC-AREQ6/7):
 * the composer route by mode and context, the per-repository fallback while
 * the server lacks it, and the designed unavailable state.
 */

import { ApiClientError } from '@agent-harbor/rest-client';
import { describe, expect, it, vi } from 'vitest';

import {
  createRestComposerAutocomplete,
  type ComposerAutocompleteClient,
} from '../composer-autocomplete';

const missing = () => new ApiClientError('Not Found', 404);

function client(overrides: Partial<ComposerAutocompleteClient> = {}): ComposerAutocompleteClient {
  return {
    composerAutocomplete: vi.fn(async () => {
      throw missing();
    }),
    repositoryAutocomplete: vi.fn(async (repositoryId: string) => ({
      repositoryId,
      query: '',
      files: [
        { path: 'src/main.rs', type: 'file', relevanceScore: 0.9 },
        { path: 'src', type: 'directory', relevanceScore: 0.8 },
      ],
      workflows: [
        {
          name: 'review',
          path: '.agents/workflows/review.yaml',
          relevanceScore: 1,
          description: 'Review it',
        },
      ],
      commands: [{ command: 'git', subcommands: ['status'], relevanceScore: 1 }],
    })),
    promptHistory: vi.fn(async () => {
      throw missing();
    }),
    listRepositories: vi.fn(async () => ({
      items: [
        { id: 'repo-recent', url: 'https://github.com/org/recent' },
        { id: 'repo-ah', url: 'https://github.com/org/agent-harbor' },
      ],
    })),
    ...overrides,
  };
}

describe('createRestComposerAutocomplete', () => {
  it('asks the composer route with the mode and the session', async () => {
    const api = client({
      composerAutocomplete: vi.fn(async () => ({
        trigger: 'slash' as const,
        needle: 'co',
        tokenStart: null,
        tokenEnd: null,
        mode: 'session' as const,
        items: [
          { label: 'compact', replacement: '/compact', kind: 'agent-command' as const, score: 1 },
        ],
        ghost: null,
        indexing: false,
      })),
    });
    const service = createRestComposerAutocomplete(api);
    const result = await service.complete({
      context: { mode: 'session', sessionId: 'sess-1' },
      trigger: 'slash',
      needle: 'co',
      limit: 25,
    });
    expect(api.composerAutocomplete).toHaveBeenCalledWith(
      { trigger: 'slash', needle: 'co', mode: 'session', sessionId: 'sess-1', limit: 25 },
      undefined,
    );
    expect(result).toEqual({
      status: 'ok',
      items: [{ label: 'compact', replacement: '/compact', kind: 'agent-command', score: 1 }],
    });
  });

  it("falls back to the repository route for a session's repository, matched by URL", async () => {
    const api = client();
    const service = createRestComposerAutocomplete(api);
    const result = await service.complete({
      context: {
        mode: 'session',
        sessionId: 's',
        repositoryUrl: 'https://github.com/org/agent-harbor.git',
      },
      trigger: 'at',
      needle: 'ma',
      limit: 10,
    });
    expect(api.repositoryAutocomplete).toHaveBeenCalledWith(
      'repo-ah',
      { q: 'ma', types: ['files'], limit: 10 },
      undefined,
    );
    expect(result).toEqual({
      status: 'ok',
      items: [
        { label: 'src/main.rs', replacement: '@src/main.rs', kind: 'workspace-file', score: 0.9 },
        { label: 'src/', replacement: '@src/', kind: 'directory', score: 0.8 },
      ],
    });
    // The missing route is learned once.
    await service.complete({
      context: { mode: 'new-task' },
      trigger: 'slash',
      needle: '',
      limit: 10,
    });
    expect(api.composerAutocomplete).toHaveBeenCalledTimes(1);
  });

  it('completes a new conversation from the most recent repository', async () => {
    const api = client();
    const result = await createRestComposerAutocomplete(api).complete({
      context: { mode: 'new-task' },
      trigger: 'slash',
      needle: 're',
      limit: 10,
    });
    expect(api.repositoryAutocomplete).toHaveBeenCalledWith(
      'repo-recent',
      expect.objectContaining({ types: ['workflows'] }),
      undefined,
    );
    expect(result).toMatchObject({
      status: 'ok',
      items: [{ replacement: '/review', kind: 'workflow', detail: 'Review it' }],
    });
  });

  it('is unavailable, with the reason, when there is no repository to ask', async () => {
    const api = client({ listRepositories: vi.fn(async () => ({ items: [] })) });
    const result = await createRestComposerAutocomplete(api).complete({
      context: { mode: 'session', sessionId: 's', repositoryUrl: 'https://example.com/x' },
      trigger: 'at',
      needle: 'x',
      limit: 10,
    });
    expect(result.status).toBe('unavailable');
  });

  it('reports a failing server rather than falling back', async () => {
    const api = client({
      composerAutocomplete: vi.fn(async () => {
        throw new ApiClientError('Internal Server Error', 500);
      }),
    });
    const result = await createRestComposerAutocomplete(api).complete({
      context: { mode: 'new-task', repositoryId: 'r' },
      trigger: 'at',
      needle: 'x',
      limit: 10,
    });
    expect(result).toEqual({ status: 'unavailable', reason: 'Internal Server Error' });
    expect(api.repositoryAutocomplete).not.toHaveBeenCalled();
  });

  it('says the history route is missing', async () => {
    const result = await createRestComposerAutocomplete(client()).history!({ mode: 'new-task' });
    expect(result.status).toBe('unavailable');
  });
});
