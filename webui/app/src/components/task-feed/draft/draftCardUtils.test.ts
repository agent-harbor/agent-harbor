/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import type { DraftTask } from '../../../lib/api';
import {
  buildDraftTaskRequest,
  buildRepositoryUpdate,
  NO_REPOSITORY,
  toRepository,
} from './draftCardUtils';

const repositoryFreeDraft: DraftTask = {
  id: 'draft-byo',
  prompt: 'Reply from the enrolled executor',
  repo: { mode: 'none' },
  agents: [{ type: 'codex', version: 'latest', instances: 1 }],
  runtime: { type: 'local' },
  delivery: { mode: 'patch' },
  createdAt: '2026-07-20T00:00:00Z',
  updatedAt: '2026-07-20T00:00:00Z',
};

describe('repository-free draft utilities', () => {
  it('round-trips the explicit no-repository selector', () => {
    expect(toRepository(repositoryFreeDraft)).toEqual(NO_REPOSITORY);
    expect(buildRepositoryUpdate(repositoryFreeDraft, NO_REPOSITORY)).toEqual({ mode: 'none' });
  });

  it('builds a local Codex task that an enrolled BYO executor can run', () => {
    expect(
      buildDraftTaskRequest({
        prompt: repositoryFreeDraft.prompt,
        repository: NO_REPOSITORY,
        branch: '',
        agents: repositoryFreeDraft.agents,
      }),
    ).toEqual({
      prompt: 'Reply from the enrolled executor',
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      agents: [{ type: 'codex', version: 'latest' }],
      output: { format: 'text', flavor: 'native' },
    });
  });

  it('keeps Git repository updates explicit', () => {
    expect(
      buildRepositoryUpdate(repositoryFreeDraft, {
        id: 'repo-1',
        name: 'agent-harbor',
        mode: 'git',
        url: 'https://github.com/example/agent-harbor.git',
        branch: 'dev',
      }),
    ).toEqual({
      mode: 'git',
      url: 'https://github.com/example/agent-harbor.git',
      branch: 'dev',
    });
  });
});
