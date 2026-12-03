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
 * item's contents. A click on a card (or Enter on the selected one) opens the
 * right sidebar with its contents when it is hidden (the operator,
 * 2026-11-24: "This should just open the sidebar"); with both sidebars
 * hidden, the cards flow into as many columns as fit. Renders from its
 * ViewModel only.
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
import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { SessionSearchBox } from '@agent-harbor/webui-shared/components/task-details/SessionSearchBox';
import { PageStatusBar } from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { emptyHistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';

import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { PageTitleCrumbs } from '../../components/layout/PageWorkspaceSwitcher';
import { StatusBarInbox } from '../../components/common/InboxNavigation';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';
import { WorkspaceSidebar } from '../../components/sidebar/WorkspaceSidebar';
import { HistorySearch } from '@agent-harbor/webui-shared/components/task-details/HistorySearch';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';
import { orgInlineText, orgToMarkdown, plainProse, prepareProse } from '../../lib/org-to-markdown';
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
  neutral: 'chip-neutral',
  brand: 'chip-brand',
  active: 'chip-active',
  queued: 'chip-queued',
  waiting: 'chip-waiting',
  warning: 'chip-warning',
  success: 'chip-success',
  skipped: 'chip-skipped',
};

const TAB_TITLES: Record<WorkspaceIndexTab, string> = { issues: 'Issues', areqs: 'AREQs' };
const NO_FACETS = emptyHistoryFacets();

/** The status word in the shared `.chip`; `nonconforming` (a file that should not exist) is outlined. */
function StatusPill(props: { status: WorkspaceIssueStatus | WorkspaceAreqStatus }): JSX.Element {
  return (
    <span
      class={`chip ${TONE_CLASS[statusTone(props.status)]} ${
        props.status === 'nonconforming' ? 'bg-transparent ring-1 ring-current ring-inset' : ''
      }`}
    >
      {statusLabel(props.status)}
    </span>
  );
}

const isTyping = (target: EventTarget | null) =>
  target instanceof HTMLElement &&
  (target.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName));

/**
 * The spec's raw `[status:…]` heading tags, which the stage chip already
 * shows: dropped from headings (and a line holding only a tag), so the stage
 * reads once. A tag quoted in prose or a table stays.
 */
const STATUS_TAG = String.raw`\x60?\[status:[^\]\n]+\]\x60?`;
const HEADING_TAG = new RegExp(String.raw`^(#{1,6}\s.*?)[ \t]*${STATUS_TAG}[ \t]*$`, 'gm');
const LONE_TAG = new RegExp(String.raw`^[ \t]*${STATUS_TAG}[ \t]*$\n?`, 'gm');
const TRAILING_TAG = new RegExp(String.raw`\s*${STATUS_TAG}\s*$`);
const withoutStatusTags = (markdown: string) =>
  markdown.replace(HEADING_TAG, '$1').replace(LONE_TAG, '');

const cardId = (key: string) => `wsix-card-${key.replace(/[^A-Za-z0-9_-]/g, '_')}`;

const SORT_CLASS =
  'h-7 rounded-md border border-bdr-interactive bg-surface-input px-1.5 text-xs text-primary disabled:opacity-50';

/** An item card: the one card surface (the session cards'), in both themes. */
const CARD_CLASS = (selected: boolean) =>
  `flex min-w-0 cursor-pointer flex-col gap-1 rounded-md border p-inset-card text-left transition-colors ${
    selected
      ? 'border-brand-primary bg-surface-hover'
      : `${SESSION_CARD_SURFACE} hover:bg-surface-hover`
  }`;

// -----------------------------------------------------------------------------
// Cards: what each item carries, nothing more
// -----------------------------------------------------------------------------

/** An issue file: its title and the drawer's status, area and recorded date. */
function IssueCard(props: { issue: WorkspaceIssue; selected: boolean; onSelect: () => void }) {
  // Org inline markup (`=verbatim=`, `~code~`) as plain text (WSI-16).
  const title = () => orgInlineText(props.issue.title);
  const area = () => (props.issue.area ? orgInlineText(props.issue.area) : '');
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
      <div class="line-clamp-2 text-[13px] leading-snug text-heading" title={title()}>
        {title()}
      </div>
      <Show when={area()}>
        <div class="truncate font-mono text-[11px] text-muted" title={area()}>
          {area()}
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
            <span class="chip chip-neutral" title={`${m.title} (${m.file})`}>
              {m.id} · {m.status}
            </span>
          )}
        </For>
      </div>
    </li>
  );
}

// -----------------------------------------------------------------------------
// Contents: the right sidebar's
// -----------------------------------------------------------------------------

function Field(props: { label: string; children: JSX.Element }): JSX.Element {
  return (
    // Label beside the value, or over it in a narrow sidebar (under 10 rem
    // for the value); a path breaks anywhere, not one segment per line (WSI-31).
    <div class="flex min-w-0 flex-wrap gap-x-2 gap-y-0.5 text-xs">
      <dt class="w-24 flex-none text-muted">{props.label}</dt>
      <dd class="min-w-0 flex-1 basis-40 font-mono text-secondary [overflow-wrap:anywhere]">
        {props.children}
      </dd>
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
        <h2 class="text-base font-semibold leading-snug text-heading">
          {orgInlineText(props.issue.title)}
        </h2>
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
        </div>
        <h2 class="text-base font-semibold leading-snug text-heading">{props.areq.title}</h2>
        <dl class="flex flex-col gap-1">
          <Field label="Spec">
            {props.areq.specPath}:{props.areq.line}
          </Field>
        </dl>
      </header>

      <Markdown
        source={prepareProse(withoutStatusTags(props.areq.text)) || '_No text under the heading._'}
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

      {/* No frame inside the sidebar (the border rule: no nested frames): one
          rule above, as the issue's text, and the body under its summary. */}
      <details class="border-t border-bdr-subtle pt-3" open>
        <summary class="cursor-pointer select-none text-xs text-secondary">
          Spec section: {props.areq.section.heading.replace(TRAILING_TAG, '')}{' '}
          <span class="font-mono text-muted">(line {props.areq.section.startLine})</span>
        </summary>
        <div class="pt-2">
          <Markdown
            source={prepareProse(withoutStatusTags(props.areq.section.text))}
            class="text-sm"
          />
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
        <Show when={!vm.error() && !vm.loading()}>
          <p class="py-2 text-xs text-secondary">
            Select {vm.tab() === 'issues' ? 'an issue' : 'an AREQ'}, or move with j and k.
          </p>
        </Show>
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
          <span class="h-4 w-1/3 animate-pulse rounded bg-surface-skeleton" />
          <span class="h-4 w-2/3 animate-pulse rounded bg-surface-skeleton" />
          <span class="h-24 w-full animate-pulse rounded bg-surface-skeleton" />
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
  /** How a selection still to be brought into view lands; null once the reader scrolls. */
  let reveal: ScrollLogicalPosition | null = null;
  /** Whether a selection was revealed yet: the first one (a link's) is centred. */
  let revealed = false;
  const revealSelected = () => {
    const key = vm.selected();
    if (!reveal || !key || !grid) return;
    grid.querySelector(`#${cardId(key)}`)?.scrollIntoView?.({ block: reveal });
  };

  onMount(() => {
    const measure = () => {
      if (!grid) return;
      const tracks = getComputedStyle(grid).gridTemplateColumns.split(' ').filter(Boolean).length;
      setColumns(Math.max(1, tracks));
      // Cards reflow as the columns, fonts and sidebars settle: keep a pending
      // reveal on its card until the reader scrolls (WSI-28).
      revealSelected();
    };
    measure();
    if (typeof ResizeObserver !== 'undefined' && grid) {
      const observer = new ResizeObserver(measure);
      observer.observe(grid);
      onCleanup(() => observer.disconnect());
    }
    const scroller = grid?.parentElement;
    if (scroller) {
      const settle = () => (reveal = null);
      for (const type of ['wheel', 'touchstart', 'pointerdown'] as const) {
        scroller.addEventListener(type, settle, { passive: true });
      }
      onCleanup(() => {
        for (const type of ['wheel', 'touchstart', 'pointerdown'] as const) {
          scroller.removeEventListener(type, settle);
        }
      });
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
      // Enter opens the selected card only from the list: elsewhere it is the
      // focused control's own (a button, a menu item).
      if (
        event.key === 'Enter' &&
        !(event.target instanceof Node && grid?.contains(event.target))
      ) {
        return;
      }
      const outcome = vm.onKey(event.key, isTyping(event.target), columns());
      if (outcome === 'focus-filter') filterInput?.focus();
      if (outcome) event.preventDefault();
    };
    document.addEventListener('keydown', onKeyDown);
    onCleanup(() => document.removeEventListener('keydown', onKeyDown));
  });

  // Keep the selected card in view as the keyboard moves it, and bring a
  // linked item (`?item=`) into the middle of the view once the listing has
  // loaded (WSI-28): after the loading skeletons have left and the cards are
  // laid out (the next frame), and again while the grid reflows (see
  // `measure`), so the scroll lands on the whole card, not mid-list.
  createEffect(() => {
    if (!grid || vm.loading() || vm.keys().length === 0) return;
    const key = vm.selected();
    // Only a selection the list loaded with (a link's) is centred; a click
    // or a key press later keeps the card where it is if it is in view.
    if (!key) {
      revealed = true;
      return;
    }
    reveal = revealed ? 'nearest' : 'center';
    revealed = true;
    const frame = requestAnimationFrame(revealSelected);
    onCleanup(() => cancelAnimationFrame(frame));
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
      {/*
        The toolbar in two rows, the left sidebar's header block (WSI-7): row
        one (New Conversation's height) the tabs, the count and the sort; row
        two the filter box; one bottom rule on the left header's y. The
        toolbar and the card grid share one inset (`inset-panel`, the
        sidebars'), so the filter box's edges and the grid's outer card edges
        coincide (the border rule: close edges align exactly).
      */}
      <div class="flex flex-col gap-2 border-b border-bdr-subtle p-inset-panel">
        <div class="flex min-w-0 items-center gap-3">
          {/* The page-level switch: the app's one underline tab (`.tab`). */}
          <div role="tablist" aria-label="Index" class="flex flex-none gap-1">
            <For each={['issues', 'areqs'] as const}>
              {tab => (
                <button
                  type="button"
                  role="tab"
                  aria-selected={vm.tab() === tab}
                  class="tab"
                  onClick={() => vm.setTab(tab)}
                  data-testid={`workspace-index-tab-${tab}`}
                >
                  {TAB_TITLES[tab]}
                </button>
              )}
            </For>
          </div>
          {/* No count while the listing loads or failed (WSI-12): never `0 of 0`.
              Never truncated: below 1024 px the noun yields, the tab names it. */}
          <span
            class="ml-auto flex-none whitespace-nowrap font-mono text-[11px] tabular-nums text-secondary"
            aria-live="polite"
            data-testid="workspace-index-count"
          >
            <Show when={!vm.loading() && !vm.error()}>
              {shown()} of {total()}
              <span class="max-lg:sr-only"> {total() === 1 ? noun() : `${noun()}s`}</span>
            </Show>
          </span>
          <label class="flex flex-none items-center gap-1.5 text-xs text-secondary">
            Sort
            <Show
              when={vm.tab() === 'issues'}
              fallback={
                <select
                  class={SORT_CLASS}
                  value={vm.areqSort()}
                  disabled={!!vm.error()}
                  onChange={event => vm.setAreqSort(event.currentTarget.value as AreqSort)}
                  data-testid="workspace-index-sort"
                >
                  <For each={AREQ_SORTS}>{s => <option value={s.value}>{s.label}</option>}</For>
                </select>
              }
            >
              <select
                class={SORT_CLASS}
                value={vm.issueSort()}
                disabled={!!vm.error()}
                onChange={event => vm.setIssueSort(event.currentTarget.value as IssueSort)}
                data-testid="workspace-index-sort"
              >
                <For each={ISSUE_SORTS}>{s => <option value={s.value}>{s.label}</option>}</For>
              </select>
            </Show>
          </label>
        </div>
        {/* Disabled with the listing missing (WSI-45): a fieldset disables the box's controls. */}
        <fieldset disabled={!!vm.error()} class="min-w-0 disabled:opacity-50">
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
        </fieldset>
      </div>

      {/* The toolbar's inset; the scroll padding keeps it on a card brought into view. */}
      <div class="min-h-0 flex-1 scroll-py-inset-panel overflow-y-auto p-inset-panel">
        <Switch>
          <Match when={vm.unavailable()}>
            {kind => (
              <div
                class="mx-auto flex max-w-md flex-col items-center gap-2 py-16 text-center"
                role="status"
                data-testid="workspace-index-unavailable"
              >
                <svg
                  class="h-8 w-8 text-muted"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.5"
                  viewBox="0 0 24 24"
                  aria-hidden="true"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    d="M3 7.5A1.5 1.5 0 0 1 4.5 6h4l2 2h9A1.5 1.5 0 0 1 21 9.5v8a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5v-10ZM9.5 12.5l5 5m0-5-5 5"
                  />
                </svg>
                <h2 class="text-sm font-semibold text-heading">
                  {kind() === 'not-hosted'
                    ? `${vm.workspaceName()} has no index here`
                    : `The ${noun()} list could not be loaded`}
                </h2>
                <p class="text-xs leading-relaxed text-secondary">
                  {kind() === 'not-hosted'
                    ? `This server does not host the checkout of ${vm.workspaceName()}, so its issues and AREQs cannot be listed. Open the workspace on the machine that hosts it, or pick another workspace in the top bar.`
                    : `The request failed: ${vm.error()}`}
                </p>
                <Show when={kind() === 'failed'}>
                  <button
                    type="button"
                    class="btn btn-secondary mt-2"
                    onClick={() => vm.retry()}
                    data-testid="workspace-index-retry"
                  >
                    Retry
                  </button>
                </Show>
              </div>
            )}
          </Match>
          <Match when={vm.loading() && total() === 0}>
            {/* Card-shaped skeletons in the grid's columns (WSI-42). */}
            <div
              class="grid grid-cols-[repeat(auto-fill,minmax(20rem,1fr))] gap-gutter-grid"
              aria-busy="true"
              aria-label="Loading"
              data-testid="workspace-index-loading"
            >
              <For each={[0, 1, 2, 3, 4, 5]}>
                {i => (
                  <div
                    class={`flex flex-col gap-2 rounded-md border p-inset-card motion-safe:animate-pulse ${SESSION_CARD_SURFACE}`}
                  >
                    <div class="flex items-center justify-between">
                      <span class="h-[1.125rem] w-14 rounded bg-surface-skeleton" />
                      <span class="h-3 w-16 rounded bg-surface-skeleton" />
                    </div>
                    <span class="h-3.5 w-11/12 rounded bg-surface-skeleton" />
                    <span
                      class={`h-3.5 rounded bg-surface-skeleton ${i % 2 ? 'w-1/2' : 'w-2/3'}`}
                    />
                    <span class="h-3 w-3/4 rounded bg-surface-skeleton" />
                  </div>
                )}
              </For>
            </div>
          </Match>
          <Match when={shown() === 0}>
            <p class="py-6 text-center text-xs text-secondary">No {noun()} matches the filter.</p>
          </Match>
        </Switch>
        <ul
          ref={grid}
          role="listbox"
          aria-label={TAB_TITLES[vm.tab()]}
          aria-activedescendant={vm.selected() ? cardId(vm.selected()!) : undefined}
          tabindex="0"
          class="grid grid-cols-[repeat(auto-fill,minmax(20rem,1fr))] gap-gutter-grid focus:outline-none"
          data-testid="workspace-index-list"
          hidden={!!vm.error() || shown() === 0}
        >
          <For each={vm.keys()}>
            {key => (
              <Switch>
                <Match when={vm.tab() === 'issues' && issueByName().get(key)}>
                  {issue => (
                    <IssueCard
                      issue={issue()}
                      selected={vm.selected() === key}
                      onSelect={() => vm.open(key)}
                    />
                  )}
                </Match>
                <Match when={vm.tab() === 'areqs' && areqById().get(key)}>
                  {areq => (
                    <AreqCard
                      areq={areq()}
                      selected={vm.selected() === key}
                      onSelect={() => vm.open(key)}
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
        crumbs={<PageTitleCrumbs services={vm.workspaceSwitcher} title={TAB_TITLES[vm.tab()]} />}
        actions={
          // The task page's search box (specs/Hub-Synced-Session-Search.md,
          // HSS4): the hub's sessions and the tree's conversations.
          <SessionSearchBox
            sources={vm.searchSources}
            {...(vm.searchValues ? { values: vm.searchValues } : {})}
            navigate={vm.openSearchHit}
            bindShortcuts
            testId="session-search"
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
        resizable
        expanded={vm.fullWidth()}
        onExpandedChange={vm.setFullWidth}
        onSidebarHide={vm.hideSidebar}
        onSidebarsFit={vm.sidebarsFit}
        sidebarLabels={{ right: 'Contents' }}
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
