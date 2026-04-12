/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { For, createMemo } from 'solid-js';

import { useSession } from '../../contexts/SessionContext';
import { type SessionsResponse } from '../../lib/server-data';

type TaskFeedHeaderProps = {
  /** Initial sessions for SSR rendering so filter options match hydrated client state. */
  initialSessions?: SessionsResponse;
};

export const TaskFeedHeader = (props: TaskFeedHeaderProps) => {
  const {
    statusFilter,
    setStatusFilter,
    statusOptions,
    sessionsData,
    repoFilter,
    setRepoFilter,
  } = useSession();

  const sessionsInfo = createMemo<SessionsResponse>(() => {
    const propData = props.initialSessions;
    const contextData = sessionsData();

    if (propData && propData.items.length > 0 && (contextData.items?.length ?? 0) === 0) {
      return propData;
    }

    return contextData;
  });

  /** Extract unique repository names from all sessions for the filter dropdown. */
  const repoOptions = createMemo(() => {
    const sessions = sessionsInfo().items ?? [];
    const seen = new Set<string>();
    const repos: { url: string; name: string }[] = [];
    for (const session of sessions) {
      const vcs = session.vcs as Record<string, unknown> | undefined;
      const url = typeof vcs?.['repo_url'] === 'string' ? vcs['repo_url'] : '';
      if (url && !seen.has(url)) {
        seen.add(url);
        const name = url.split('/').pop()?.replace('.git', '') || url;
        repos.push({ url, name });
      }
    }
    return repos;
  });

  const currentRepoFilter = () => {
    const selectedRepo = repoFilter();
    if (!selectedRepo) {
      return '';
    }

    const hasSelectedRepo = repoOptions().some(repo => repo.url === selectedRepo);
    return hasSelectedRepo ? selectedRepo : '';
  };

  return (
    <div class="flex items-center gap-4 border-b border-gray-800/60 px-4 py-2 text-xs">
      <span class="font-bold text-gray-400 uppercase tracking-wide">Existing tasks</span>

      <div class="flex items-center gap-3 text-gray-500" role="group" aria-label="Task filters">
        <label class="flex items-center gap-1.5">
          <span class="text-gray-500">Repo</span>
          <select
            data-testid="repo-filter"
            class="cursor-pointer rounded border border-gray-800 bg-[#0d1117] px-2 py-0.5 text-xs text-gray-300 focus:border-cyan-400/50 focus:ring-1 focus:ring-cyan-400/30 focus:outline-none"
            aria-label="Filter sessions by repository"
            value={currentRepoFilter()}
            onInput={event => {
              setRepoFilter(event.currentTarget.value);
            }}
          >
            <option value="">
              All
            </option>
            <For each={repoOptions()}>
              {repo => (
                <option value={repo.url}>
                  {repo.name}
                </option>
              )}
            </For>
          </select>
        </label>

        <label class="flex items-center gap-1.5">
          <span class="text-gray-500">Status</span>
          <select
            id="status-filter"
            data-testid="status-filter"
            class="cursor-pointer rounded border border-gray-800 bg-[#0d1117] px-2 py-0.5 text-xs text-gray-300 focus:border-cyan-400/50 focus:ring-1 focus:ring-cyan-400/30 focus:outline-none"
            aria-label="Filter sessions by status"
            value={statusFilter()}
            onInput={event => {
              setStatusFilter(event.currentTarget.value);
            }}
          >
            <For each={statusOptions}>
              {option => <option value={option.value}>{option.label}</option>}
            </For>
          </select>
        </label>
      </div>
    </div>
  );
};
