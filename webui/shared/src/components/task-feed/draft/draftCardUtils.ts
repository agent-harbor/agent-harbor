/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { CreateTaskRequest, DraftTask, DraftUpdate, ExtensionsRequest } from '../../../api.js';
import { TASK_EXECUTOR_LABEL, TASK_SERVER_LABEL } from '../../../api.js';
import { format, t } from '../../../l10n';
import { accountChoiceSettings } from '../../../viewmodel/account-picker-vm.js';
import type { LaunchAccountChoice } from './LaunchOptionsModal.js';

/** An agent chosen for a draft and how many of it to launch. */
export type AgentSelection = {
  model: string;
  instances: number;
};

export type DraftRepository = {
  id: string;
  name: string;
  mode?: 'git' | 'none';
  url?: string;
  branch?: string;
  keywords?: string[];
};

/** "No repository": the repository choice of a task that runs in none. */
export const noRepositoryLabel = (): string => format(t`No repository`);

/** "Repository": the repository picker's label (the draft card, the launch dialog). */
export const repositoryLabel = (): string => format(t`Repository`);

/** "Branch": the Git branch picker's label (the draft card, the launch dialog). */
export const branchLabel = (): string => format(t({ ctx: 'git branch' })`Branch`);

/**
 * Repository-free tasks are the portable baseline for an enrolled executor.
 * They let a hosted user run an agent without first registering a Git checkout.
 */
export const NO_REPOSITORY: DraftRepository = {
  id: '__no_repository__',
  // Formatted when read, so it follows the current locale.
  get name() {
    return noRepositoryLabel();
  },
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
  /**
   * The per-task Extension overrides assembled from the launch dialog's EX13/EX17
   * Extensions toggles. Threaded straight onto {@link CreateTaskRequest.extensions} so a
   * task launched with per-task Extensions selected carries them to the server. Only
   * attached when it actually deviates from the layered `[extensions] default` set
   * (i.e. carries a `with` or `without` entry) — an empty request stays absent so
   * the server falls through to the layered defaults exactly as before.
   */
  extensions?: ExtensionsRequest;
  /**
   * The fleet target chosen in the launch dialog (Self-Hosted-Fleet M14): the
   * local daemon creates the task on `server`, which places it on `executor`
   * or on an executor advertising every one of `requires`. Absent (or an
   * empty server): the task runs on this machine.
   */
  fleet?: DraftFleetTarget;
  /**
   * What the launch dialog's Account rows chose for each agent of the draft
   * (ACCP-AREQ2). An account is carried as that agent's `settings.account`, a
   * strategy other than the default as its `settings.accountsStrategy`; a row
   * left on the default adds neither. A choice whose agent is no longer the
   * draft's at that position is ignored.
   */
  accountChoices?: LaunchAccountChoice[];
}): CreateTaskRequest => {
  const primaryAgent = input.agents[0];
  if (!primaryAgent) {
    throw new Error(format(t`No agent selected`));
  }
  if (input.repository.mode !== 'none' && !input.repository.url) {
    throw new Error(format(t`Selected Git repository has no URL`));
  }

  const request: CreateTaskRequest = {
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
    agents: input.agents.map((agent, index) => {
      const settings = accountChoiceSettings(
        accountChoiceFor(input.accountChoices, index, agent.type),
      );
      return {
        type: agent.type,
        version: agent.version,
        // An entry the draft launched more than once says so; one instance is
        // the server's default and stays unsaid.
        ...(agent.instances !== undefined && agent.instances > 1 ? { count: agent.instances } : {}),
        ...(Object.keys(settings).length > 0 ? { settings } : {}),
      };
    }),
    output: {
      format: 'text',
      flavor: 'native',
    },
  };

  if (extrasRequestHasEntries(input.extensions)) {
    request.extensions = input.extensions;
  }

  const fleet = input.fleet;
  if (fleet && fleet.server.trim()) {
    request.labels = {
      ...(request.labels ?? {}),
      [TASK_SERVER_LABEL]: fleet.server.trim(),
      ...(fleet.executor?.trim() ? { [TASK_EXECUTOR_LABEL]: fleet.executor.trim() } : {}),
    };
    const requires = (fleet.requires ?? []).map(requiredFeature).filter(entry => entry.feature);
    if (requires.length > 0) {
      request.requires = requires;
    }
  }

  return request;
};

/**
 * The choice of the Account row at `index`, only while that row is still for
 * the draft's agent at that position (a pin never lands on another agent).
 */
const accountChoiceFor = (
  choices: LaunchAccountChoice[] | undefined,
  index: number,
  agentType: string,
): LaunchAccountChoice['choice'] => {
  const entry = choices?.[index];
  return entry && entry.agent === agentType ? entry.choice : null;
};

/** A launch's fleet target (see `buildDraftTaskRequest`'s `fleet`). */
export type DraftFleetTarget = {
  server: string;
  executor?: string;
  requires?: string[];
};

/**
 * One required feature as the task contract takes it: `name` or
 * `name@<semver requirement>` (`os.linux`, `gpu.cuda@>=12`).
 */
export const requiredFeature = (text: string): { feature: string; versionReq?: string } => {
  const [feature, versionReq] = text.trim().split('@', 2);
  return versionReq?.trim()
    ? { feature: (feature ?? '').trim(), versionReq: versionReq.trim() }
    : { feature: (feature ?? '').trim() };
};

/**
 * Whether a {@link ExtensionsRequest} actually carries a per-task override — a `with`
 * selector or a `without` removal. An empty request (the default when no offered
 * Extension deviates from its default) contributes nothing and is left off the
 * task-create request so the server keeps using the layered `[extensions] default`.
 */
export const extrasRequestHasEntries = (
  extensions: ExtensionsRequest | undefined,
): extensions is ExtensionsRequest =>
  (extensions?.with?.length ?? 0) > 0 || (extensions?.without?.length ?? 0) > 0;
