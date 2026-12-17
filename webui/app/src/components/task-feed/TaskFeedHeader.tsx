/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal, createMemo, For, onMount, Show } from 'solid-js';
import {
  STATUS_DOT_CLASS,
  statusTone,
} from '@agent-harbor/webui-shared/components/common/status-tone';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { useSession } from '../../contexts/SessionContext';
import { FilterSelect } from '../layout/FilterSelect';
import { type SessionsResponse } from '../../lib/server-data';

/** The status filter's dot: the shared status tone of the state filtered on. */
const statusDot = (value: string): string => STATUS_DOT_CLASS[statusTone(value)];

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
    // 16 px under the launcher (a section gap): its bottom edge and the filter
    // selects' top edges were 4 px apart (Design-System.md, "Borders").
    <div
      class="mt-4 mb-2 flex flex-wrap items-center gap-2"
      role="group"
      aria-label={format(t`Task filters`)}
      data-testid="task-feed-filters"
    >
      <FilterSelect
        testId="repo-filter"
        ariaLabel={format(t`Filter sessions by repository`)}
        value={currentRepoFilter()}
        onChange={setRepoFilter}
        active={currentRepoFilter() !== ''}
        indicator={
          <span class="flex h-4 w-4 items-center justify-center rounded bg-brand/15 text-[11px] leading-none font-bold text-brand">
            {currentRepoFilter() ? repoMark(currentRepoFilter()) : '✱'}
          </span>
        }
      >
        <option value="">{format(t`All repos`)}</option>
        <Show when={hydrated()}>
          <For each={repoOptions()}>{repo => <option value={repo.url}>{repo.name}</option>}</For>
        </Show>
      </FilterSelect>

      <FilterSelect
        id="status-filter"
        testId="status-filter"
        ariaLabel={format(t`Filter sessions by status`)}
        value={statusFilter()}
        onChange={setStatusFilter}
        active={statusFilter() !== ''}
        indicator={<span class={`h-2 w-2 rounded-full ${statusDot(statusFilter())}`} />}
      >
        <For each={statusOptions}>
          {option => <option value={option.value}>{option.label}</option>}
        </For>
      </FilterSelect>

      <FilterSelect
        testId="sort-order"
        ariaLabel={format(t`Order the sessions`)}
        value={sortOrder()}
        onChange={value => setSortOrder(value === 'inbox' ? 'inbox' : 'newest')}
        active={sortOrder() !== 'newest'}
      >
        <option value="newest">{format(t({ ctx: 'sort order' })`Newest`)}</option>
        <option value="inbox">{format(t`Inbox order`)}</option>
      </FilterSelect>

      <Show when={(sessionsInfo().items?.length ?? 0) > 1}>
        <a
          href={`/replay/canvas?sessions=${encodeURIComponent(
            (sessionsInfo().items ?? []).map(s => s.id).join(','),
          )}`}
          class="ms-auto inline-flex h-7 items-center rounded-md border border-bdr-subtle bg-surface-elevated px-2.5 text-xs font-medium text-brand hover:bg-surface-hover"
          data-testid="task-feed-replay-canvas-link"
        >
          {format(t`Replay in Canvas`)}
        </a>
      </Show>
    </div>
  );
};
