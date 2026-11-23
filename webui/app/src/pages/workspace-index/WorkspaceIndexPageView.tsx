/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index's browse page, `/workspaces/:id/issues` and
 * `/workspaces/:id/areqs` (specs/Workspace-Index.md, WSIX-AREQ4): the page top
 * bar with the workspace selector and the search, the tabs, the status filter
 * and the sort, the list beside the selected item's detail, and the page status
 * bar. Renders from its ViewModel only.
 */

import { Title } from '@solidjs/meta';
import { For, Match, Show, Switch, createEffect, onCleanup, onMount, type JSX } from 'solid-js';
import type {
  WorkspaceAreq,
  WorkspaceAreqDetail,
  WorkspaceAreqStatus,
  WorkspaceIssue,
  WorkspaceIssueDetail,
  WorkspaceIssueStatus,
} from '@agent-harbor/rest-client';
import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import {
  PageStatusBar,
  STATUS_BAR_CHIP_CLASS,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';

import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { PageWorkspaceSwitcher } from '../../components/layout/PageWorkspaceSwitcher';
import { StatusBarInbox } from '../../components/common/InboxNavigation';
import { Markdown } from '../../components/markdown/Markdown';
import { orgToMarkdown, prepareProse } from '../../lib/org-to-markdown';
import {
  AREQ_SORTS,
  ISSUE_SORTS,
  statusLabel,
  statusTone,
  type AreqSort,
  type IssueSort,
  type StatusTone,
  type WorkspaceIndexTab,
} from '../../viewmodel/workspace-index-vm';
import type { WorkspaceIndexPageVM } from './workspace-index-page-vm';

const TONE_CLASS: Record<StatusTone, string> = {
  active: 'bg-status-active/15 text-status-active',
  warning: 'bg-status-warning/15 text-status-warning',
  success: 'bg-status-success/15 text-status-success',
  error: 'bg-status-error/15 text-status-error',
  neutral: 'bg-status-neutral/15 text-status-neutral',
};

const TAB_TITLES: Record<WorkspaceIndexTab, string> = { issues: 'Issues', areqs: 'AREQs' };

function StatusPill(props: { status: WorkspaceIssueStatus | WorkspaceAreqStatus }): JSX.Element {
  return (
    <span
      class={`inline-flex h-5 flex-none items-center whitespace-nowrap rounded px-1.5 text-[10px] font-semibold uppercase tracking-wide ${TONE_CLASS[statusTone(props.status)]}`}
    >
      {statusLabel(props.status)}
    </span>
  );
}

const isTyping = (target: EventTarget | null) =>
  target instanceof HTMLElement &&
  (target.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName));

const rowId = (key: string) => `wsix-row-${key.replace(/[^A-Za-z0-9_-]/g, '_')}`;

// -----------------------------------------------------------------------------
// Rows
// -----------------------------------------------------------------------------

function IssueRow(props: { issue: WorkspaceIssue; selected: boolean; onSelect: () => void }) {
  return (
    <li
      id={rowId(props.issue.name)}
      role="option"
      aria-selected={props.selected}
      class={`cursor-pointer border-l-2 px-3 py-2 ${
        props.selected
          ? 'border-brand-primary bg-surface-hover'
          : 'border-transparent hover:bg-surface-hover/50'
      }`}
      onClick={() => props.onSelect()}
      data-testid="workspace-index-row"
    >
      <div class="flex items-center gap-2">
        <StatusPill status={props.issue.status} />
        <span class="ml-auto flex-none font-mono text-[11px] text-muted">
          {props.issue.recorded ?? ''}
        </span>
      </div>
      <div class="mt-1 line-clamp-2 text-[13px] leading-snug text-heading">{props.issue.title}</div>
      <Show when={props.issue.area}>
        <div class="mt-0.5 truncate font-mono text-[11px] text-muted">{props.issue.area}</div>
      </Show>
    </li>
  );
}

function AreqRow(props: { areq: WorkspaceAreq; selected: boolean; onSelect: () => void }) {
  return (
    <li
      id={rowId(props.areq.id)}
      role="option"
      aria-selected={props.selected}
      class={`cursor-pointer border-l-2 px-3 py-2 ${
        props.selected
          ? 'border-brand-primary bg-surface-hover'
          : 'border-transparent hover:bg-surface-hover/50'
      }`}
      onClick={() => props.onSelect()}
      data-testid="workspace-index-row"
    >
      <div class="flex items-center gap-2">
        <StatusPill status={props.areq.status} />
        <span class="font-mono text-[11px] font-semibold text-secondary">{props.areq.id}</span>
        <Show when={props.areq.outstanding && props.areq.evidence.length > 0}>
          <span
            class="rounded border border-bdr-subtle px-1 text-[10px] text-muted"
            title="Code or tests already cite this id; it may be implemented without a milestone saying so"
          >
            cited
          </span>
        </Show>
      </div>
      <div class="mt-1 line-clamp-2 text-[13px] leading-snug text-heading">
        {props.areq.title || props.areq.id}
      </div>
      <div class="mt-0.5 truncate font-mono text-[11px] text-muted">{props.areq.specPath}</div>
    </li>
  );
}

// -----------------------------------------------------------------------------
// Details
// -----------------------------------------------------------------------------

function Field(props: { label: string; children: JSX.Element }): JSX.Element {
  return (
    <div class="flex min-w-0 gap-2 text-xs">
      <dt class="w-24 flex-none text-muted">{props.label}</dt>
      <dd class="min-w-0 break-words font-mono text-secondary">{props.children}</dd>
    </div>
  );
}

function IssueDetailView(props: { issue: WorkspaceIssueDetail }): JSX.Element {
  return (
    <article class="flex flex-col gap-3" data-testid="workspace-index-issue-detail">
      <header class="flex flex-col gap-2">
        <div class="flex flex-wrap items-center gap-2">
          <StatusPill status={props.issue.status} />
          <Show when={props.issue.statusText && props.issue.statusText !== props.issue.status}>
            <span class="text-xs text-muted">{props.issue.statusText}</span>
          </Show>
        </div>
        <h2 class="text-base font-semibold leading-snug text-heading">{props.issue.title}</h2>
        <dl class="flex flex-col gap-1">
          <Field label="File">{props.issue.path}</Field>
          <Show when={props.issue.area}>
            <Field label="Area">{props.issue.area}</Field>
          </Show>
          <Show when={props.issue.recorded}>
            <Field label="Recorded">{props.issue.recorded}</Field>
          </Show>
          <Show when={props.issue.observedIn}>
            <Field label="Observed in">{props.issue.observedIn}</Field>
          </Show>
        </dl>
      </header>
      <div class="border-t border-bdr-subtle pt-3">
        <Markdown
          source={prepareProse(orgToMarkdown(props.issue.text, { title: false }))}
          class="text-sm"
          testId="workspace-index-issue-text"
        />
        <Show when={props.issue.truncated}>
          <p class="mt-2 text-xs text-muted">
            The file is longer than the server sends; open it in the checkout.
          </p>
        </Show>
      </div>
    </article>
  );
}

function AreqDetailView(props: { areq: WorkspaceAreqDetail }): JSX.Element {
  return (
    <article class="flex flex-col gap-3" data-testid="workspace-index-areq-detail">
      <header class="flex flex-col gap-2">
        <div class="flex flex-wrap items-center gap-2">
          <StatusPill status={props.areq.status} />
          <span class="font-mono text-xs font-semibold text-secondary">{props.areq.id}</span>
          <Show when={props.areq.statusTag}>
            <span class="font-mono text-[11px] text-muted">[status:{props.areq.statusTag}]</span>
          </Show>
        </div>
        <h2 class="text-base font-semibold leading-snug text-heading">{props.areq.title}</h2>
        <dl class="flex flex-col gap-1">
          <Field label="Spec">
            {props.areq.specPath}:{props.areq.line}
          </Field>
        </dl>
      </header>

      <section class="rounded border border-bdr-subtle bg-surface-card p-3">
        <Markdown
          source={prepareProse(props.areq.text) || '_No text under the heading._'}
          class="text-sm"
        />
      </section>

      <section class="flex flex-col gap-1.5">
        <h3 class="text-xs font-semibold uppercase tracking-wide text-muted">Milestones</h3>
        <Show
          when={props.areq.milestones.length > 0}
          fallback={<p class="text-xs text-muted">No milestone cites it.</p>}
        >
          <ul class="flex flex-col gap-1">
            <For each={props.areq.milestones}>
              {m => (
                <li class="flex min-w-0 items-baseline gap-2 text-xs">
                  <span class="flex-none font-mono text-secondary">{m.id}</span>
                  <span class="min-w-0 truncate text-primary" title={m.file}>
                    {m.title}
                  </span>
                  <span class="ml-auto flex-none font-mono text-muted">{m.status}</span>
                </li>
              )}
            </For>
          </ul>
        </Show>
      </section>

      <section class="flex flex-col gap-1.5" data-testid="workspace-index-evidence">
        <h3 class="text-xs font-semibold uppercase tracking-wide text-muted">Evidence</h3>
        <Show
          when={props.areq.evidence.length > 0}
          fallback={<p class="text-xs text-muted">No code or test cites the id.</p>}
        >
          <ul class="flex flex-col gap-1">
            <For each={props.areq.evidence}>
              {e => (
                <li class="flex min-w-0 items-center gap-2 text-xs">
                  <span class="w-28 flex-none text-muted">{e.kind}</span>
                  <span class="min-w-0 truncate font-mono text-secondary" title={e.path}>
                    {e.path}
                  </span>
                </li>
              )}
            </For>
          </ul>
          <p class="text-[11px] text-muted">
            Files that name the id. A citation is not a passing test, and it never changes the
            status.
          </p>
        </Show>
      </section>

      <details class="rounded border border-bdr-subtle" open>
        <summary class="cursor-pointer select-none px-3 py-2 text-xs text-secondary">
          Spec context: {props.areq.section.heading}{' '}
          <span class="font-mono text-muted">(line {props.areq.section.startLine})</span>
        </summary>
        <div class="border-t border-bdr-subtle px-3 py-2">
          <Markdown source={prepareProse(props.areq.section.text)} class="text-sm" />
          <Show when={props.areq.section.truncated}>
            <p class="mt-2 text-xs text-muted">The section continues in the spec file.</p>
          </Show>
        </div>
      </details>

      <p class="text-[11px] leading-relaxed text-muted">
        Status from this checkout alone: its tag, and the milestones that cite it. Whether it was
        reviewed, merged or shipped needs the AREQ ledger.
      </p>
    </article>
  );
}

// -----------------------------------------------------------------------------
// The page
// -----------------------------------------------------------------------------

export function WorkspaceIndexPageView(props: { vm: WorkspaceIndexPageVM }): JSX.Element {
  const vm = props.vm;
  let search: HTMLInputElement | undefined;
  let list: HTMLUListElement | undefined;

  onMount(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
      const outcome = vm.onKey(event.key, isTyping(event.target));
      if (outcome === 'focus-search') search?.focus();
      if (outcome) event.preventDefault();
    };
    document.addEventListener('keydown', onKeyDown);
    onCleanup(() => document.removeEventListener('keydown', onKeyDown));
  });

  // Keep the selected row in view as the keyboard moves it.
  createEffect(() => {
    const key = vm.selected();
    if (!key || !list) return;
    list.querySelector(`#${rowId(key)}`)?.scrollIntoView?.({ block: 'nearest' });
  });

  const options = () => (vm.tab() === 'issues' ? vm.issueStatusOptions() : vm.areqStatusOptions());
  const shown = () => (vm.tab() === 'issues' ? vm.issues().length : vm.areqs().length);
  const total = () =>
    vm.tab() === 'issues'
      ? (vm.issueList()?.items.length ?? 0)
      : (vm.areqList()?.items.length ?? 0);
  const noun = () => (vm.tab() === 'issues' ? 'issue' : 'AREQ');

  return (
    <div class="flex h-full min-h-0 flex-col bg-surface-page" data-testid="workspace-index-page">
      <Title>{`${TAB_TITLES[vm.tab()]} — Agent Harbor`}</Title>
      <PageTopBar
        testId="workspace-index-top-bar"
        left={
          <Show when={vm.menuSections}>
            {sections => <HamburgerMenu sections={sections()()} isActive={() => false} />}
          </Show>
        }
        crumbs={
          <div class="flex min-w-0 items-center gap-2">
            <div class="flex flex-none items-center gap-1">
              <PageWorkspaceSwitcher services={vm.workspaceSwitcher} separator />
            </div>
            <h1 class="min-w-0 truncate text-sm font-semibold text-heading">
              {TAB_TITLES[vm.tab()]}
            </h1>
          </div>
        }
        actions={
          <label class="relative flex items-center">
            <span class="sr-only">Search {TAB_TITLES[vm.tab()]}</span>
            <input
              ref={search}
              type="search"
              value={vm.query()}
              onInput={event => vm.setQuery(event.currentTarget.value)}
              placeholder={vm.tab() === 'issues' ? 'Search issues  /' : 'Search AREQs  /'}
              class="h-7 w-44 rounded border border-bdr bg-surface-input px-2 text-xs text-primary placeholder-muted focus:border-bdr-active focus:outline-none sm:w-64"
              data-testid="workspace-index-search"
            />
          </label>
        }
      />

      {/* Tabs, status filter and sort. */}
      <div class="flex flex-wrap items-center gap-x-3 gap-y-2 border-b border-bdr-subtle px-3 py-2">
        <div role="tablist" aria-label="Index" class="flex rounded border border-bdr-subtle p-0.5">
          <For each={['issues', 'areqs'] as const}>
            {tab => (
              <button
                type="button"
                role="tab"
                aria-selected={vm.tab() === tab}
                class={`h-6 rounded px-2.5 text-xs font-medium ${
                  vm.tab() === tab
                    ? 'bg-surface-hover text-heading'
                    : 'text-secondary hover:text-heading'
                }`}
                onClick={() => vm.setTab(tab)}
                data-testid={`workspace-index-tab-${tab}`}
              >
                {TAB_TITLES[tab]}
              </button>
            )}
          </For>
        </div>

        <div class="flex flex-wrap items-center gap-1" role="group" aria-label="Status filter">
          <button
            type="button"
            aria-pressed={vm.statuses().size === 0}
            class={`h-6 rounded border px-2 text-[11px] ${
              vm.statuses().size === 0
                ? 'border-bdr-active text-heading'
                : 'border-bdr-subtle text-muted hover:text-heading'
            }`}
            onClick={() => vm.showAllStatuses()}
          >
            all
          </button>
          <For each={options()}>
            {option => (
              <button
                type="button"
                aria-pressed={vm.statuses().has(option.status)}
                class={`h-6 rounded border px-2 text-[11px] ${
                  vm.statuses().has(option.status)
                    ? 'border-bdr-active text-heading'
                    : 'border-bdr-subtle text-muted hover:text-heading'
                }`}
                onClick={() => vm.toggleStatus(option.status)}
                data-testid={`workspace-index-status-${option.status}`}
              >
                {statusLabel(option.status)}{' '}
                <span class="font-mono tabular-nums text-muted">{option.count}</span>
              </button>
            )}
          </For>
        </div>

        <span class="ml-auto font-mono text-[11px] tabular-nums text-muted" aria-live="polite">
          {shown()} of {total()}
        </span>
        <label class="flex items-center gap-1.5 text-[11px] text-muted">
          Sort
          <Show
            when={vm.tab() === 'issues'}
            fallback={
              <select
                class="h-6 rounded border border-bdr bg-surface-input px-1 text-[11px] text-primary"
                value={vm.areqSort()}
                onChange={event => vm.setAreqSort(event.currentTarget.value as AreqSort)}
                data-testid="workspace-index-sort"
              >
                <For each={AREQ_SORTS}>{s => <option value={s.value}>{s.label}</option>}</For>
              </select>
            }
          >
            <select
              class="h-6 rounded border border-bdr bg-surface-input px-1 text-[11px] text-primary"
              value={vm.issueSort()}
              onChange={event => vm.setIssueSort(event.currentTarget.value as IssueSort)}
              data-testid="workspace-index-sort"
            >
              <For each={ISSUE_SORTS}>{s => <option value={s.value}>{s.label}</option>}</For>
            </select>
          </Show>
        </label>
      </div>

      <div class="flex min-h-0 flex-1 flex-col md:flex-row">
        <ul
          ref={list}
          role="listbox"
          aria-label={TAB_TITLES[vm.tab()]}
          aria-activedescendant={vm.selected() ? rowId(vm.selected()!) : undefined}
          tabindex="0"
          class="max-h-[45%] min-h-0 flex-none divide-y divide-bdr-subtle overflow-y-auto border-b border-bdr-subtle focus:outline-none md:max-h-none md:w-[42%] md:min-w-[20rem] md:max-w-[36rem] md:border-b-0 md:border-r"
          data-testid="workspace-index-list"
        >
          <Switch>
            <Match when={vm.error()}>
              <li class="px-3 py-6 text-center text-xs text-muted">
                The index is not available for this workspace: {vm.error()}
              </li>
            </Match>
            <Match when={vm.loading() && total() === 0}>
              <For each={[0, 1, 2, 3, 4, 5]}>
                {() => (
                  <li class="flex flex-col gap-2 px-3 py-3" aria-hidden="true">
                    <span class="h-3 w-1/4 animate-pulse rounded bg-surface-hover" />
                    <span class="h-3 w-3/4 animate-pulse rounded bg-surface-hover" />
                  </li>
                )}
              </For>
            </Match>
            <Match when={shown() === 0}>
              <li class="px-3 py-6 text-center text-xs text-muted">
                No {noun()} matches the search and the status filter.
              </li>
            </Match>
            <Match when={vm.tab() === 'issues'}>
              <For each={vm.issues()}>
                {issue => (
                  <IssueRow
                    issue={issue}
                    selected={vm.selected() === issue.name}
                    onSelect={() => vm.select(issue.name)}
                  />
                )}
              </For>
            </Match>
            <Match when={vm.tab() === 'areqs'}>
              <For each={vm.areqs()}>
                {areq => (
                  <AreqRow
                    areq={areq}
                    selected={vm.selected() === areq.id}
                    onSelect={() => vm.select(areq.id)}
                  />
                )}
              </For>
            </Match>
          </Switch>
        </ul>

        <section
          class="min-h-0 min-w-0 flex-1 overflow-y-auto px-4 py-3"
          aria-label="Detail"
          data-testid="workspace-index-detail"
        >
          <Switch
            fallback={
              <p class="py-10 text-center text-xs text-muted" hidden={!!vm.error()}>
                Select {vm.tab() === 'issues' ? 'an issue' : 'an AREQ'}, or move with j and k.
              </p>
            }
          >
            <Match when={vm.selected() && vm.detailError()}>
              <p class="py-10 text-center text-xs text-muted">
                {vm.selected()} could not be read: {vm.detailError()}
              </p>
            </Match>
            <Match
              when={
                vm.tab() === 'issues' &&
                vm.issueDetail()?.name === vm.selected() &&
                vm.issueDetail()
              }
            >
              {issue => <IssueDetailView issue={issue()} />}
            </Match>
            <Match
              when={
                vm.tab() === 'areqs' && vm.areqDetail()?.id === vm.selected() && vm.areqDetail()
              }
            >
              {areq => <AreqDetailView areq={areq()} />}
            </Match>
            <Match when={vm.selected() && vm.detailLoading()}>
              <div class="flex flex-col gap-2 py-2" aria-busy="true">
                <span class="h-4 w-1/3 animate-pulse rounded bg-surface-hover" />
                <span class="h-4 w-2/3 animate-pulse rounded bg-surface-hover" />
                <span class="h-24 w-full animate-pulse rounded bg-surface-hover" />
              </div>
            </Match>
          </Switch>
        </section>
      </div>

      <PageStatusBar
        testId="workspace-index-status-bar"
        label="Status"
        start={
          <>
            <span class={STATUS_BAR_CHIP_CLASS} data-testid="workspace-index-shown">
              {shown()} of {total()} {noun()}
              {total() === 1 ? '' : 's'} shown
            </span>
            <span class={`${STATUS_BAR_CHIP_CLASS} hidden sm:inline-flex`}>
              j/k move · / search · [ ] tabs
            </span>
          </>
        }
        trailing={<StatusBarInbox />}
      />
    </div>
  );
}
