/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal, createMemo, For, onMount, Show } from 'solid-js';

import { useSession } from '../../contexts/SessionContext';
import { FilterSelect } from '../layout/FilterSelect';
import { type SessionsResponse } from '../../lib/server-data';

/** The status filter's dot: the story's colours, one per state. */
const STATUS_DOT: Record<string, string> = {
  running: 'bg-orange-400',
  completed: 'bg-green-400',
  failed: 'bg-red-400',
  paused: 'bg-yellow-400',
};
const statusDot = (value: string): string => STATUS_DOT[value] ?? 'bg-gray-400';

/** A repository's one-letter mark in its filter pill, from the last path segment of its URL. */
const repoMark = (url: string): string => {
  const name =
    url
      .replace(/\.git$/, '')
      .split(/[/:]/)
      .filter(Boolean)
      .pop() ?? '';
  return (name[0] ?? '✱').toUpperCase();
};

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
    <div
      class="mb-2 mt-1 flex items-center gap-1 text-[10px]"
      role="group"
      aria-label="Task filters"
      data-testid="task-feed-filters"
    >
      <FilterSelect
        testId="repo-filter"
        ariaLabel="Filter sessions by repository"
        value={currentRepoFilter()}
        onChange={setRepoFilter}
        indicator={
          <span class="flex h-4 w-4 items-center justify-center rounded bg-brand/20 text-[7px] font-bold text-brand">
            {currentRepoFilter() ? repoMark(currentRepoFilter()) : '✱'}
          </span>
        }
      >
        <option value="">All repos</option>
        <Show when={hydrated()}>
          <For each={repoOptions()}>{repo => <option value={repo.url}>{repo.name}</option>}</For>
        </Show>
      </FilterSelect>

      <FilterSelect
        id="status-filter"
        testId="status-filter"
        ariaLabel="Filter sessions by status"
        value={statusFilter()}
        onChange={setStatusFilter}
        indicator={<span class={`h-1.5 w-1.5 rounded-full ${statusDot(statusFilter())}`} />}
      >
        <For each={statusOptions}>
          {option => <option value={option.value}>{option.label}</option>}
        </For>
      </FilterSelect>

      <FilterSelect
        testId="sort-order"
        ariaLabel="Order the sessions"
        value={sortOrder()}
        onChange={value => setSortOrder(value === 'inbox' ? 'inbox' : 'newest')}
      >
        <option value="newest">Newest</option>
        <option value="inbox">Inbox order</option>
      </FilterSelect>
    </div>
  );
};
