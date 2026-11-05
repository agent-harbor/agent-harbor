/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal, createMemo, For, onMount, Show } from 'solid-js';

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
    sortOrder,
    setSortOrder,
  } = useSession();

  const sessionsInfo = createMemo<SessionsResponse>(() => {
    const propData = props.initialSessions;
    const contextData = sessionsData();

    if (propData && propData.items.length > 0 && (contextData.items?.length ?? 0) === 0) {
      return propData;
    }

    return contextData;
  });

  // Gate dynamic <option> rendering until after hydration to avoid SSR mismatch.
  // Server-rendered <select> contains only the static "All" option; dynamic repo
  // options are added on the client once hydration completes.
  const [hydrated, setHydrated] = createSignal(false);
  onMount(() => setHydrated(true));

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
    <div class="flex items-center gap-4 border-b border-bdr/60 px-4 py-2 text-xs">
      <span class="font-bold text-secondary uppercase tracking-wide">Existing tasks</span>

      <div class="flex items-center gap-3 text-muted" role="group" aria-label="Task filters">
        <label class="flex items-center gap-1.5">
          <span class="text-muted">Repo</span>
          <select
            data-testid="repo-filter"
            class="cursor-pointer appearance-none rounded-md border border-bdr bg-surface-overlay px-3 py-1.5 pr-8 text-sm text-primary focus:border-cyan-400/50 focus:ring-1 focus:ring-cyan-400/30 focus:outline-none"
            style={{
              'background-image': `url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='12' height='12' viewBox='0 0 24 24' fill='none' stroke='%239ca3af' stroke-width='2' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M6 9l6 6 6-6'/%3E%3C/svg%3E")`,
              'background-repeat': 'no-repeat',
              'background-position': 'right 0.5rem center',
            }}
            aria-label="Filter sessions by repository"
            value={currentRepoFilter()}
            onInput={event => {
              setRepoFilter(event.currentTarget.value);
            }}
          >
            <option value="">All</option>
            <Show when={hydrated()}>
              <For each={repoOptions()}>
                {repo => <option value={repo.url}>{repo.name}</option>}
              </For>
            </Show>
          </select>
        </label>

        <label class="flex items-center gap-1.5">
          <span class="text-muted">Status</span>
          <select
            id="status-filter"
            data-testid="status-filter"
            class="cursor-pointer appearance-none rounded-md border border-bdr bg-surface-overlay px-3 py-1.5 pr-8 text-sm text-primary focus:border-cyan-400/50 focus:ring-1 focus:ring-cyan-400/30 focus:outline-none"
            style={{
              'background-image': `url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='12' height='12' viewBox='0 0 24 24' fill='none' stroke='%239ca3af' stroke-width='2' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M6 9l6 6 6-6'/%3E%3C/svg%3E")`,
              'background-repeat': 'no-repeat',
              'background-position': 'right 0.5rem center',
            }}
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

        <label class="flex items-center gap-1.5">
          <span class="text-muted">Sort</span>
          <select
            data-testid="sort-order"
            class="cursor-pointer rounded-md border border-bdr bg-surface-overlay px-3 py-1.5 text-sm text-primary focus:border-cyan-400/50 focus:ring-1 focus:ring-cyan-400/30 focus:outline-none"
            aria-label="Order the sessions"
            value={sortOrder()}
            onInput={event =>
              setSortOrder(event.currentTarget.value === 'inbox' ? 'inbox' : 'newest')
            }
          >
            <option value="newest">Newest</option>
            <option value="inbox">Inbox order</option>
          </select>
        </label>
      </div>
    </div>
  );
};
