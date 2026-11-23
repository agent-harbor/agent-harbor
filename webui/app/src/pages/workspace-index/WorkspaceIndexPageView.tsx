/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The workspace index's browse page, `/workspaces/:id/issues` and
 * `/workspaces/:id/areqs` (specs/Workspace-Index.md, WSIX-AREQ4), in the task
 * page's shell (the operator, 2026-11-23): the page top bar with the sidebar
 * toggles, the workspace selector and the global search; the left sidebar of
 * running sessions; the centre column listing the issues or AREQs as cards,
 * with the sidebars' filter box; and the right sidebar showing the selected
 * item's contents. With the right sidebar hidden, the selected card's contents
 * open under its row of cards, as an accordion; with both hidden, the cards
 * flow into as many columns as fit. Renders from its ViewModel only.
 */

import { Title } from '@solidjs/meta';
import {
  For,
  Match,
  Show,
  Switch,
  createEffect,
  createMemo,
  createSignal,
  onCleanup,
  onMount,
  type JSX,
} from 'solid-js';
import type {
  WorkspaceAreq,
  WorkspaceAreqDetail,
  WorkspaceAreqStatus,
  WorkspaceIssue,
  WorkspaceIssueDetail,
  WorkspaceIssueStatus,
} from '@agent-harbor/rest-client';
import {
  PageTopBar,
  TopBarSearch,
} from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { PageStatusBar } from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { emptyHistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';

import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { PageWorkspaceSwitcher } from '../../components/layout/PageWorkspaceSwitcher';
import { StatusBarInbox } from '../../components/common/InboxNavigation';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';
import { WorkspaceSidebar } from '../../components/sidebar/WorkspaceSidebar';
import { HistorySearch } from '../../components/task-details/HistorySearch';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '../../components/task-details/TaskDetailsShell';
import { orgToMarkdown, plainProse, prepareProse } from '../../lib/org-to-markdown';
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
const NO_FACETS = emptyHistoryFacets();
/** The sentinel entry of the grid where the accordion's contents go. */
const ACCORDION = '\u0000accordion';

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

const cardId = (key: string) => `wsix-card-${key.replace(/[^A-Za-z0-9_-]/g, '_')}`;

const CARD_CLASS = (selected: boolean) =>
  `flex min-w-0 cursor-pointer flex-col gap-1 rounded-md border px-3 py-2 text-left transition-colors ${
    selected
      ? 'border-brand-primary bg-surface-hover'
      : 'border-bdr-subtle bg-surface-card hover:border-bdr hover:bg-surface-hover/50'
  }`;

// -----------------------------------------------------------------------------
// Cards: what each item carries, nothing more
// -----------------------------------------------------------------------------

/** An issue file: its title and the drawer's status, area and recorded date. */
function IssueCard(props: { issue: WorkspaceIssue; selected: boolean; onSelect: () => void }) {
  return (
    <li
      id={cardId(props.issue.name)}
      role="option"
      aria-selected={props.selected}
      class={CARD_CLASS(props.selected)}
      onClick={() => props.onSelect()}
      data-testid="workspace-index-row"
    >
      <div class="flex items-center gap-2">
        <StatusPill status={props.issue.status} />
        <span class="ml-auto flex-none font-mono text-[11px] text-muted">
          {props.issue.recorded ?? ''}
        </span>
      </div>
      <div class="line-clamp-2 text-[13px] leading-snug text-heading">{props.issue.title}</div>
      <Show when={props.issue.area}>
        <div class="truncate font-mono text-[11px] text-muted" title={props.issue.area!}>
          {props.issue.area}
        </div>
      </Show>
    </li>
  );
}

/** An AREQ card: its id, tag, title, short text, spec file and citing milestones. */
function AreqCard(props: { areq: WorkspaceAreq; selected: boolean; onSelect: () => void }) {
  return (
    <li
      id={cardId(props.areq.id)}
      role="option"
      aria-selected={props.selected}
      class={CARD_CLASS(props.selected)}
      onClick={() => props.onSelect()}
      data-testid="workspace-index-row"
    >
      <div class="flex items-center gap-2">
        <StatusPill status={props.areq.status} />
        <span class="font-mono text-[11px] font-semibold text-secondary">{props.areq.id}</span>
      </div>
      <div class="text-[13px] font-medium leading-snug text-heading">
        {props.areq.title || props.areq.id}
      </div>
      <Show when={props.areq.text}>
        <div class="line-clamp-4 text-[12px] leading-snug text-secondary">
          {plainProse(props.areq.text)}
        </div>
      </Show>
      <div class="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 pt-0.5">
        <span class="min-w-0 truncate font-mono text-[11px] text-muted">
          {props.areq.specPath}:{props.areq.line}
        </span>
        <For each={props.areq.milestones}>
          {m => (
            <span
              class="rounded border border-bdr-subtle px-1 font-mono text-[10px] text-muted"
              title={`${m.title} (${m.file})`}
            >
              {m.id} · {m.status}
            </span>
          )}
        </For>
      </div>
    </li>
  );
}

// -----------------------------------------------------------------------------
// Contents: the right sidebar's, or the accordion's
// -----------------------------------------------------------------------------

function Field(props: { label: string; children: JSX.Element }): JSX.Element {
  return (
    <div class="flex min-w-0 gap-2 text-xs">
      <dt class="w-24 flex-none text-muted">{props.label}</dt>
      <dd class="min-w-0 break-words font-mono text-secondary">{props.children}</dd>
    </div>
  );
}

function IssueContents(props: { issue: WorkspaceIssueDetail }): JSX.Element {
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

function AreqContents(props: { areq: WorkspaceAreqDetail }): JSX.Element {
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

      <Markdown
        source={prepareProse(props.areq.text) || '_No text under the heading._'}
        class="text-sm"
      />

      <Show when={props.areq.milestones.length > 0}>
        <section class="flex flex-col gap-1.5">
          <h3 class="text-xs font-semibold uppercase tracking-wide text-muted">Milestones</h3>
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
        </section>
      </Show>

      <details class="rounded border border-bdr-subtle" open>
        <summary class="cursor-pointer select-none px-3 py-2 text-xs text-secondary">
          Spec section: {props.areq.section.heading}{' '}
          <span class="font-mono text-muted">(line {props.areq.section.startLine})</span>
        </summary>
        <div class="border-t border-bdr-subtle px-3 py-2">
          <Markdown source={prepareProse(props.areq.section.text)} class="text-sm" />
          <Show when={props.areq.section.truncated}>
            <p class="mt-2 text-xs text-muted">The section continues in the spec file.</p>
          </Show>
        </div>
      </details>
    </article>
  );
}

function Contents(props: { vm: WorkspaceIndexPageVM }): JSX.Element {
  const vm = props.vm;
  return (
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
        when={vm.tab() === 'issues' && vm.issueDetail()?.name === vm.selected() && vm.issueDetail()}
      >
        {issue => <IssueContents issue={issue()} />}
      </Match>
      <Match
        when={vm.tab() === 'areqs' && vm.areqDetail()?.id === vm.selected() && vm.areqDetail()}
      >
        {areq => <AreqContents areq={areq()} />}
      </Match>
      <Match when={vm.selected() && vm.detailLoading()}>
        <div class="flex flex-col gap-2 py-2" aria-busy="true">
          <span class="h-4 w-1/3 animate-pulse rounded bg-surface-hover" />
          <span class="h-4 w-2/3 animate-pulse rounded bg-surface-hover" />
          <span class="h-24 w-full animate-pulse rounded bg-surface-hover" />
        </div>
      </Match>
    </Switch>
  );
}

// -----------------------------------------------------------------------------
// The page
// -----------------------------------------------------------------------------

export function WorkspaceIndexPageView(props: { vm: WorkspaceIndexPageVM }): JSX.Element {
  const vm = props.vm;
  let filterInput: HTMLInputElement | undefined;
  let grid: HTMLUListElement | undefined;
  /** How many cards a row of the grid holds (measured; 1 in a narrow column). */
  const [columns, setColumns] = createSignal(1);

  onMount(() => {
    const measure = () => {
      if (!grid) return;
      const tracks = getComputedStyle(grid).gridTemplateColumns.split(' ').filter(Boolean).length;
      setColumns(Math.max(1, tracks));
    };
    measure();
    if (typeof ResizeObserver !== 'undefined' && grid) {
      const observer = new ResizeObserver(measure);
      observer.observe(grid);
      onCleanup(() => observer.disconnect());
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
      const outcome = vm.onKey(event.key, isTyping(event.target), columns());
      if (outcome === 'focus-filter') filterInput?.focus();
      if (outcome) event.preventDefault();
    };
    document.addEventListener('keydown', onKeyDown);
    onCleanup(() => document.removeEventListener('keydown', onKeyDown));
  });

  // Keep the selected card in view as the keyboard moves it.
  createEffect(() => {
    const key = vm.selected();
    // Also once the listing has loaded, so a linked item is brought into view.
    if (!key || !grid || vm.keys().length === 0) return;
    // In the accordion, the card goes to the top so its contents below it show.
    grid
      .querySelector(`#${cardId(key)}`)
      ?.scrollIntoView?.({ block: vm.accordion() ? 'start' : 'nearest' });
  });

  /**
   * The grid's entries: the cards' keys, and in the accordion the contents'
   * sentinel after the last card of the selected card's row.
   */
  const entries = createMemo(() => {
    const keys = vm.keys();
    const selected = vm.selected();
    const at = selected === undefined ? -1 : keys.indexOf(selected);
    if (!vm.accordion() || at < 0) return keys;
    const rowEnd = Math.min(
      keys.length - 1,
      Math.floor(at / columns()) * columns() + columns() - 1,
    );
    return [...keys.slice(0, rowEnd + 1), ACCORDION, ...keys.slice(rowEnd + 1)];
  });
  const issueByName = createMemo(() => new Map(vm.issues().map(i => [i.name, i])));
  const areqById = createMemo(() => new Map(vm.areqs().map(a => [a.id, a])));
  const shown = () => vm.keys().length;
  const total = () =>
    vm.tab() === 'issues'
      ? (vm.issueList()?.items.length ?? 0)
      : (vm.areqList()?.items.length ?? 0);
  const noun = () => (vm.tab() === 'issues' ? 'issue' : 'AREQ');

  const listing = (
    <section
      class="flex min-h-0 min-w-0 flex-1 flex-col"
      aria-label={TAB_TITLES[vm.tab()]}
      data-testid="workspace-index-center"
    >
      {/* Tabs, the filter box and the sort. */}
      <div class="flex flex-wrap items-center gap-2 border-b border-bdr-subtle px-3 py-2">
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
        <div class="min-w-[14rem] flex-1">
          <HistorySearch
            language={vm.filterLanguage()}
            value={vm.filter()}
            onChange={vm.setFilter}
            facets={NO_FACETS}
            placeholder={`Filter ${vm.tab() === 'issues' ? 'issues' : 'AREQs'}… Type ? for help`}
            inputLabel={`Filter the ${vm.tab() === 'issues' ? 'issues' : 'AREQs'}`}
            noAdvanced
            inputRef={input => (filterInput = input)}
            testId="workspace-index-filter"
            inputTestId="workspace-index-filter-input"
          />
        </div>
        <span class="font-mono text-[11px] tabular-nums text-muted" aria-live="polite">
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

      <div class="min-h-0 flex-1 overflow-y-auto p-3">
        <Switch>
          <Match when={vm.error()}>
            <p class="py-6 text-center text-xs text-muted">
              The index is not available for this workspace: {vm.error()}
            </p>
          </Match>
          <Match when={vm.loading() && total() === 0}>
            <div
              class="grid grid-cols-[repeat(auto-fill,minmax(20rem,1fr))] gap-2"
              aria-hidden="true"
            >
              <For each={[0, 1, 2, 3, 4, 5]}>
                {() => <span class="h-20 animate-pulse rounded-md bg-surface-hover" />}
              </For>
            </div>
          </Match>
          <Match when={shown() === 0}>
            <p class="py-6 text-center text-xs text-muted">No {noun()} matches the filter.</p>
          </Match>
        </Switch>
        <ul
          ref={grid}
          role="listbox"
          aria-label={TAB_TITLES[vm.tab()]}
          aria-activedescendant={vm.selected() ? cardId(vm.selected()!) : undefined}
          tabindex="0"
          class="grid grid-cols-[repeat(auto-fill,minmax(20rem,1fr))] items-start gap-2 focus:outline-none"
          data-testid="workspace-index-list"
          hidden={!!vm.error() || shown() === 0}
        >
          <For each={entries()}>
            {key => (
              <Switch>
                <Match when={key === ACCORDION}>
                  <li
                    class="col-span-full rounded-md border border-bdr-active bg-surface-card px-4 py-3"
                    role="presentation"
                    data-testid="workspace-index-accordion"
                  >
                    <Contents vm={vm} />
                  </li>
                </Match>
                <Match when={vm.tab() === 'issues' && issueByName().get(key)}>
                  {issue => (
                    <IssueCard
                      issue={issue()}
                      selected={vm.selected() === key}
                      onSelect={() =>
                        vm.select(vm.selected() === key && vm.accordion() ? undefined : key)
                      }
                    />
                  )}
                </Match>
                <Match when={vm.tab() === 'areqs' && areqById().get(key)}>
                  {areq => (
                    <AreqCard
                      areq={areq()}
                      selected={vm.selected() === key}
                      onSelect={() =>
                        vm.select(vm.selected() === key && vm.accordion() ? undefined : key)
                      }
                    />
                  )}
                </Match>
              </Switch>
            )}
          </For>
        </ul>
      </div>
    </section>
  );

  return (
    <div class="flex h-full min-h-0 flex-col bg-surface-page" data-testid="workspace-index-page">
      <Title>{`${TAB_TITLES[vm.tab()]} — Agent Harbor`}</Title>
      <PageTopBar
        testId="workspace-index-top-bar"
        left={
          <>
            <TaskDetailsSidebarToggleButton
              side="left"
              label="Toggle the conversations and branches sidebar"
              active={vm.layout().isTaskListVisible}
              onClick={() => vm.toggleTree()}
              maximized={vm.fullWidth() === 'left'}
              otherMaximized={vm.fullWidth() === 'right'}
              onMaximizedChange={maximized => vm.setFullWidth(maximized ? 'left' : null)}
            />
            <Show when={vm.menuSections}>
              {sections => <HamburgerMenu sections={sections()()} isActive={() => false} />}
            </Show>
          </>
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
          // The task page's global search, its own control and behaviour.
          <TopBarSearch
            complete={vm.searchCompletions}
            onSelect={vm.openSearchCompletion}
            bindShortcut
            testId="workspace-index-global-search"
          />
        }
        right={
          <TaskDetailsSidebarToggleButton
            side="right"
            label="Toggle the contents sidebar"
            active={vm.layout().isFilesVisible}
            onClick={() => vm.toggleDetail()}
            maximized={vm.fullWidth() === 'right'}
            otherMaximized={vm.fullWidth() === 'left'}
            onMaximizedChange={maximized => vm.setFullWidth(maximized ? 'right' : null)}
          />
        }
      />
      <TaskDetailsShell
        class="min-h-0 flex-1"
        layout={vm.layout()}
        testId="workspace-index-shell"
        taskListAlwaysVisible
        filesAlwaysVisible
        resizable
        expanded={vm.fullWidth()}
        onExpandedChange={vm.setFullWidth}
        taskList={<WorkspaceSidebar vm={vm.sidebar} />}
        center={listing}
        files={
          <section
            class="h-full min-h-0 overflow-y-auto px-4 py-3"
            aria-label="Contents"
            data-testid="workspace-index-detail"
          >
            <Contents vm={vm} />
          </section>
        }
      />
      <PageStatusBar
        testId="workspace-index-status-bar"
        label="Status"
        trailing={<StatusBarInbox />}
      />
    </div>
  );
}
