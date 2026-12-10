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

import { For, Match, Show, Switch, createMemo, type JSX } from 'solid-js';
import type {
  WorkspaceAreq,
  WorkspaceAreqDetail,
  WorkspaceAreqStatus,
  WorkspaceIssue,
  WorkspaceIssueDetail,
  WorkspaceIssueStatus,
} from '@agent-harbor/rest-client';
import { emptyHistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';

import { BrowsePageFrame } from '../../components/browse-page/BrowsePageFrame';
import { CardList, CardListSkeleton } from '../../components/browse-page/CardList';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';
import { HistorySearch } from '@agent-harbor/webui-shared/components/task-details/HistorySearch';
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
/**
 * The most files of each kind the daemon's index holds (WSI-13;
 * specs/Agentic-Issue-Tracking.md § The Daemon's In-Memory Index).
 */
const INDEX_LIMIT = 5000;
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

const SORT_CLASS =
  'h-7 rounded-md border border-bdr-interactive bg-surface-input px-1.5 text-xs text-primary disabled:opacity-50';

// -----------------------------------------------------------------------------
// Cards: what each item carries, nothing more (the list draws their frames)
// -----------------------------------------------------------------------------

/** An issue file: its title and the drawer's status, area and recorded date. */
function IssueCard(props: { issue: WorkspaceIssue }) {
  // Org inline markup (`=verbatim=`, `~code~`) as plain text (WSI-16).
  const title = () => orgInlineText(props.issue.title);
  const area = () => (props.issue.area ? orgInlineText(props.issue.area) : '');
  return (
    <>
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
    </>
  );
}

/** An AREQ card: its id, tag, title, short text, spec file and citing milestones. */
function AreqCard(props: { areq: WorkspaceAreq }) {
  return (
    <>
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
    </>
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

  const issueByName = createMemo(() => new Map(vm.issues().map(i => [i.name, i])));
  const areqById = createMemo(() => new Map(vm.areqs().map(a => [a.id, a])));
  const shown = () => vm.keys().length;
  const total = () =>
    vm.tab() === 'issues'
      ? (vm.issueList()?.items.length ?? 0)
      : (vm.areqList()?.items.length ?? 0);
  const noun = () => (vm.tab() === 'issues' ? 'issue' : 'AREQ');
  /**
   * WSI-13: the index holds at most {@link INDEX_LIMIT} files of each kind
   * (specs/Agentic-Issue-Tracking.md § The Daemon's In-Memory Index); the
   * list answer says when it reached that limit.
   */
  const truncated = () =>
    !vm.loading() &&
    !vm.error() &&
    (vm.tab() === 'issues' ? vm.issueList()?.truncated : vm.areqList()?.truncated) === true;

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
              Never truncated: below 1024 px the noun yields, the tab names it;
              a truncated count (WSI-13) keeps only `N of 5,000` there (the
              note under the toolbar says the rest), read whole by a screen
              reader. */}
          <span
            class="ml-auto flex-none whitespace-nowrap font-mono text-[11px] tabular-nums text-secondary"
            aria-live="polite"
            data-testid="workspace-index-count"
          >
            <Show when={!vm.loading() && !vm.error()}>
              <Show
                when={truncated()}
                fallback={
                  <>
                    {shown()} of {total()}
                    <span class="max-lg:sr-only"> {total() === 1 ? noun() : `${noun()}s`}</span>
                  </>
                }
              >
                {/* The limit counts files: issue files are issues, while one
                    spec file holds many AREQs. */}
                <Show
                  when={vm.tab() === 'issues'}
                  fallback={
                    <>
                      {shown().toLocaleString('en-US')}
                      <span class="max-lg:sr-only">
                        {' '}
                        {shown() === 1 ? 'AREQ' : 'AREQs'}
                      </span> in <span class="max-lg:sr-only">the first </span>
                      {INDEX_LIMIT.toLocaleString('en-US')} spec files
                    </>
                  }
                >
                  {shown().toLocaleString('en-US')} of{' '}
                  <span class="max-lg:sr-only">the first </span>
                  {INDEX_LIMIT.toLocaleString('en-US')}
                  <span class="max-lg:sr-only"> indexed issues</span>
                </Show>
              </Show>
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
      {/* WSI-13: one line under the toolbar while the index is at its limit. */}
      <Show when={truncated()}>
        <p
          class="border-b border-bdr-subtle px-inset-panel py-1.5 text-xs text-secondary"
          role="note"
          data-testid="workspace-index-truncated"
        >
          The index holds the first {INDEX_LIMIT.toLocaleString('en-US')}{' '}
          {vm.tab() === 'issues' ? 'issue' : 'spec'} files; the workspace's other files are not
          indexed, so no filter can find them.
        </p>
      </Show>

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
            <CardListSkeleton testId="workspace-index-loading" />
          </Match>
          <Match when={shown() === 0}>
            <p class="py-6 text-center text-xs text-secondary">No {noun()} matches the filter.</p>
          </Match>
        </Switch>
        <CardList
          keys={vm.keys()}
          selected={vm.selected()}
          idPrefix="wsix"
          label={TAB_TITLES[vm.tab()]}
          testId="workspace-index-list"
          cardTestId="workspace-index-row"
          hidden={!!vm.error() || shown() === 0}
          loading={vm.loading()}
          onSelect={key => vm.open(key)}
          onKey={vm.onKey}
          onFocusFilter={() => filterInput?.focus()}
          card={key => (
            <Switch>
              <Match when={vm.tab() === 'issues' && issueByName().get(key)}>
                {issue => <IssueCard issue={issue()} />}
              </Match>
              <Match when={vm.tab() === 'areqs' && areqById().get(key)}>
                {areq => <AreqCard areq={areq()} />}
              </Match>
            </Switch>
          )}
        />
      </div>
    </section>
  );

  return (
    <BrowsePageFrame
      shell={vm}
      // WSIX-AREQ8: the crumb names this page's workspace, not the selected one.
      workspaceId={vm.workspaceId()}
      title={TAB_TITLES[vm.tab()]}
      testId="workspace-index"
      rightToggleLabel="Toggle the contents sidebar"
      center={listing}
      contents={
        <section
          class="h-full min-h-0 overflow-y-auto px-4 py-3"
          aria-label="Contents"
          data-testid="workspace-index-detail"
        >
          <Contents vm={vm} />
        </section>
      }
    />
  );
}
