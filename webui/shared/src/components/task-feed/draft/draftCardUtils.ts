/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { CreateTaskRequest, DraftTask, DraftUpdate } from '../../../api.js';
import type { AgentSelection } from './ModelMultiSelect.js';

export type DraftRepository = {
  id: string;
  name: string;
  mode?: 'git' | 'none';
  url?: string;
  branch?: string;
  keywords?: string[];
};

/**
 * Repository-free tasks are the portable baseline for an enrolled executor.
 * They let a hosted user run an agent without first registering a Git checkout.
 */
export const NO_REPOSITORY: DraftRepository = {
  id: '__no_repository__',
  name: 'No repository',
  mode: 'none',
  keywords: ['none', 'scratch', 'standalone'],
};

export const agentToAgentSelection = (agent: DraftTask['agents'][number]): AgentSelection => ({
  model: `${agent.type.charAt(0).toUpperCase() + agent.type.slice(1)} ${agent.version.replace(/-/g, ' ')}`,
  instances: (agent as { instances?: number }).instances || 1,
});

export const selectionsToAgents = (selections: AgentSelection[]): DraftTask['agents'] =>
  selections.map(selection => {
    const [type, ...versionParts] = selection.model.toLowerCase().split(' ');
    return {
      type: type || 'unknown',
      version: versionParts.join('-') || 'latest',
      instances: selection.instances,
    };
  });

export const toRepository = (draft: DraftTask): DraftRepository | null =>
  draft.repo
    ? draft.repo.mode === 'none'
      ? { ...NO_REPOSITORY }
      : {
          id: draft.repo.url || 'unknown',
          name:
            draft.repo.url?.split('/').pop()?.replace('.git', '') || draft.repo.branch || 'unknown',
          mode: 'git',
          ...(draft.repo.url !== undefined && { url: draft.repo.url }),
          ...(draft.repo.branch !== undefined && { branch: draft.repo.branch }),
        }
    : null;

export const buildRepositoryUpdate = (
  draft: DraftTask,
  repository: DraftRepository,
): NonNullable<DraftUpdate['repo']> =>
  repository.mode === 'none'
    ? { mode: 'none' }
    : {
        mode: 'git',
        ...(repository.url !== undefined && { url: repository.url }),
        ...(repository.branch !== undefined && { branch: repository.branch }),
      };

export const buildBranchUpdate = (
  draft: DraftTask,
  branch: string | null,
): NonNullable<DraftUpdate['repo']> => ({
  mode: (draft.repo?.mode ?? 'git') as DraftTask['repo']['mode'],
  branch: branch || '',
  ...(draft.repo?.url !== undefined && { url: draft.repo.url }),
});

export const countAgents = (selections: AgentSelection[]): number =>
  selections.reduce((total, selection) => total + selection.instances, 0);

export const buildDraftTaskRequest = (input: {
  prompt: string;
  repository: DraftRepository;
  branch: string;
  agents: DraftTask['agents'];
}): CreateTaskRequest => {
  const primaryAgent = input.agents[0];
  if (!primaryAgent) {
    throw new Error('No agent selected');
  }
  if (input.repository.mode !== 'none' && !input.repository.url) {
    throw new Error('Selected Git repository has no URL');
  }

  return {
    prompt: input.prompt,
    repo:
      input.repository.mode === 'none'
        ? { mode: 'none' }
        : {
            mode: 'git',
            url: input.repository.url!,
            branch: input.branch,
          },
    runtime: {
      type: input.repository.mode === 'none' ? 'local' : 'devcontainer',
    },
    agents: [
      {
        type: primaryAgent.type,
        version: primaryAgent.version,
      },
    ],
    output: {
      format: 'text',
      flavor: 'native',
    },
  };
};
