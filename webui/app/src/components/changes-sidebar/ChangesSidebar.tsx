/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The changes sidebar (Task-Details-Review-Sidebar.md RS-AREQ9..RS-AREQ14).
 *
 * One component for every page that shows it: the task-details page (branch
 * scope) and the Manager conversation page (Manager scope). It takes a
 * `ChangesApi`, so the page decides between the real REST client and the mock.
 *
 * Level-triggered (FM-AREQ40): the sidebar re-reads the ledger on a period
 * while mounted, so what needs the operator stays shown until the state
 * changes; nothing here is a dismissible notification.
 */

import {
  For,
  Match,
  Show,
  Switch,
  createEffect,
  createMemo,
  createSignal,
  on,
  onCleanup,
  onMount,
  type JSX,
} from 'solid-js';
import { createStore, reconcile } from 'solid-js/store';
import {
  STATUS_DOT_CLASS,
  STATUS_PILL_CLASS,
  statusTone,
} from '@agent-harbor/webui-shared/components/common/status-tone';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';

import type {
  Areq,
  BranchChanges,
  ChangesApi,
  ChangesScope,
  FileChange,
  ManagerCommentInput,
  ManagerCommentResult,
  MilestoneReview,
  ReviewRecord,
  AreqChangeKind,
} from './changes-api';
import { createHttpChangesApi } from './changes-api';
import { sortVerifications } from './milestone-review';
import {
  CHANGES_POLL_MS,
  DEFAULT_BRANCH_GROUPING,
  DEFAULT_UNDELIVERED_GROUPING,
  KEEP_IMPLEMENTATION_DETAILS_TAB,
  UNDELIVERED_COLLAPSED_BY_DEFAULT,
  type BranchGrouping,
  type UndeliveredGrouping,
} from './changes-config';
import { emptyHistoryFacets } from '@agent-harbor/webui-shared/lib/history-completion';
import { replaceFilterKey } from '@agent-harbor/webui-shared/lib/filter-language';
import {
  CHANGES_FILTER_SPEC,
  changesCompletionLanguage,
  changesFilterValues,
  parseChangesQuery,
} from './changes-query';
import { HistorySearch } from '@agent-harbor/webui-shared/components/task-details/HistorySearch';
import {
  ADVANCED_PANEL_FRAME,
  AdvancedPanelClear,
  AdvancedPanelSection,
  AdvancedPanelSegmented,
} from '@agent-harbor/webui-shared/components/task-details/HistoryAdvancedSearchPanel';
import { AreqCard, SIDEBAR_CARD, type AreqCardProps, type AreqField } from './AreqCard';
import { ChangedFilesPanel, type DiffRange } from './ChangedFilesPanel';
import type { SelectedRange } from './SelectionComment';
import { SIDEBAR_HEADING } from '../sidebar/sidebar-heading';
import { hasSpecializedRenderer, rendererFor } from './spec-renderers/registry';
import { SpecDocumentView, type SpecDocumentMode } from './spec-renderers/SpecDocumentView';
import { documentFileSummary, specDocuments, type SpecDocument } from './spec-renderers/spec-kinds';
// One card surface for both sidebars (the left card grid's): raised above
// the section, inside a >= 3:1 boundary, never the page's near-black.
import {
  areqFilterItem,
  areqsInScope,
  chooseInitialTab,
  groupFilterItem,
  milestoneFilterItem,
  filterAreqs,
  filterMilestones,
  filterScopeGroups,
  filesForTab,
  managerCommentText,
  scopeGroups,
  sidebarTabs,
  specFileSummaries,
  verificationCounts,
  splitAreqs,
  stageLabel,
  toModifiedFile,
  undeliveredGroups,
  uniqueFiles,
  type ScopeData,
  type ScopeGroup,
  type SidebarTabId,
} from './changes-vm';

export interface ChangesSidebarProps {
  api: ChangesApi;
  scope: ChangesScope;
  /** Poll period in ms; `0` disables polling (tests). Default `CHANGES_POLL_MS`. */
  pollMs?: number;
  /**
   * Whether the page holding the sidebar is on screen (a warm task page is
   * not): the poll skips its ticks while it is not, and while the browser tab
   * is hidden. Absent: always.
   */
  active?: () => boolean;
  /** Opens a session (a session working on an AREQ). */
  onOpenSession?: (sessionId: string) => void;
  /** A range comment reached the Manager, in this conversation. */
  onCommentSent?: (conversationId: string) => void;
  /** The tab to open on instead of RS-AREQ13's choice (Storybook). */
  initialTab?: SidebarTabId;
  /** The filter box's text to open with (Storybook). */
  initialFilter?: string;
  /** Opens the Undelivered block (Storybook). */
  initialUndeliveredOpen?: boolean;
  /**
   * The Code category's view, when the page has its own (the task page's diff
   * of the session, with Load Full File and the context files). Absent: the
   * scope groups' diffs.
   */
  renderCode?: () => JSX.Element;
  /** Opens a file a milestone names (Key Source Files, a test's file). */
  onOpenFile?: (path: string) => void;
  /**
   * The Specs tab's document to open with (Storybook, tests): its key (a file
   * path or a catalog directory), the view, the source file, and the
   * renderer's initial state.
   */
  initialSpecDocument?: {
    key: string;
    mode?: SpecDocumentMode;
    source?: string;
    renderer?: Record<string, string>;
  };
  class?: string;
}

/** A spec document opened in the Specs tab: the branch it is read from and its key. */
interface OpenSpecDocument {
  /** The branch name; absent: the scope's first (a story's initial document). */
  branch?: string;
  key: string;
}

/** Wrapper clients without `sendToManager` post through the REST routes directly. */
function sendToManagerFallback(input: ManagerCommentInput): Promise<ManagerCommentResult> {
  const send = createHttpChangesApi().sendToManager;
  if (!send) return Promise.reject(new Error('Sending to the Manager is not available'));
  return send(input);
}

export function ChangesSidebar(props: ChangesSidebarProps): JSX.Element {
  // A store reconciled by id keeps each AREQ's object identity across polls, so a card's
  // open inline editor and its draft survive the 5 s refresh.
  const [areqs, setAreqs] = createStore<Areq[]>([]);
  const [scopeData, setScopeData] = createSignal<ScopeData | undefined>();
  const [milestones, setMilestones] = createSignal<MilestoneReview[]>([]);
  const [error, setError] = createSignal<string | undefined>();
  const [loaded, setLoaded] = createSignal(false);
  const [tab, setTab] = createSignal<SidebarTabId | undefined>(props.initialTab);
  const [userPickedTab, setUserPickedTab] = createSignal(props.initialTab !== undefined);
  const [grouping, setGrouping] = createSignal<BranchGrouping>(DEFAULT_BRANCH_GROUPING);
  // The filter box's text, one per category (the operator, 2026-11-19: the
  // filter sits under the tab bar, as filters may be section-specific); a
  // category without its own starts from `initialFilter`.
  const [filters, setFilters] = createSignal<Partial<Record<SidebarTabId, string>>>({});
  const filterFor = (id: SidebarTabId) => filters()[id] ?? props.initialFilter ?? '';
  const currentTab = () => tab() ?? 'areqs';
  const filter = () => filterFor(currentTab());
  const setFilter = (text: string) => setFilters(prev => ({ ...prev, [currentTab()]: text }));
  const [undeliveredOpen, setUndeliveredOpen] = createSignal(
    props.initialUndeliveredOpen ?? !UNDELIVERED_COLLAPSED_BY_DEFAULT,
  );
  const [undeliveredBy, setUndeliveredBy] = createSignal<UndeliveredGrouping>(
    DEFAULT_UNDELIVERED_GROUPING,
  );

  // The Specs tab's opened document (SSR-AREQ4): the card list until one is opened.
  const [openDoc, setOpenDoc] = createSignal<OpenSpecDocument | undefined>(
    props.initialSpecDocument ? { key: props.initialSpecDocument.key } : undefined,
  );

  const tabs = sidebarTabs({ keepImplementationDetails: KEEP_IMPLEMENTATION_DETAILS_TAB });
  // The tab row scrolls where even the short labels do not fit; a fade marks a clipped edge.
  let tabList: HTMLDivElement | undefined;
  const [tabOverflow, setTabOverflow] = createSignal({ start: false, end: false });
  // Below 420 px (the tab bar's short-label width) the filter box's placeholder
  // takes the short noun too, so "Type ? for help" is never clipped (RSB-6).
  const [narrow, setNarrow] = createSignal(false);
  const updateTabOverflow = () => {
    if (!tabList) return;
    const bar = tabList.parentElement;
    if (bar) setNarrow(bar.clientWidth < 420);
    const { scrollLeft, scrollWidth, clientWidth } = tabList;
    const next = { start: scrollLeft > 1, end: scrollLeft + clientWidth < scrollWidth - 1 };
    const prev = tabOverflow();
    if (prev.start !== next.start || prev.end !== next.end) setTabOverflow(next);
    // Only whole tabs show: one cut by a chevron (its room) fades out whole,
    // so no label is ever half-hidden and no count orphaned (RSB-3).
    const from = scrollLeft + (next.start ? TAB_EDGE : 0) - 1;
    const to = scrollLeft + clientWidth - (next.end ? TAB_EDGE : 0) + 1;
    tabBoxes().forEach((b, i) => {
      const tab = tabList!.children[i] as HTMLElement;
      tab.toggleAttribute('data-clipped', b.left < from || b.right > to);
    });
  };
  const tabListFade = (): JSX.CSSProperties | undefined => {
    const { start, end } = tabOverflow();
    if (!start && !end) return undefined;
    // The chevron buttons (24 px) cover the ends; the text fades out under
    // their last 8 px, so no tab is ever hard-cut at the edge.
    const mask = `linear-gradient(to right, ${start ? 'transparent 20px, black 32px' : 'black'}, ${
      end ? 'black calc(100% - 32px), transparent calc(100% - 20px)' : 'black'
    })`;
    return { 'mask-image': mask, '-webkit-mask-image': mask };
  };
  /** The tabs' boxes in the row's scroll coordinates. */
  const tabBoxes = () =>
    tabList
      ? Array.from(tabList.children, el => {
          const left = (el as HTMLElement).offsetLeft - tabList!.offsetLeft;
          return { left, right: left + (el as HTMLElement).offsetWidth };
        })
      : [];
  /**
   * A scroll position where a whole tab starts right after the start chevron
   * (never a count orphaned by a label under the chevron, RSB-3).
   */
  const snapTabs = (target: number): number => {
    if (!tabList) return 0;
    const max = tabList.scrollWidth - tabList.clientWidth;
    if (target <= 0) return 0;
    if (target >= max) return max;
    const first = tabBoxes().find(b => b.left >= target + TAB_EDGE);
    return first ? Math.min(max, Math.max(0, first.left - TAB_EDGE)) : max;
  };
  const scrollTabs = (direction: -1 | 1) => {
    if (!tabList) return;
    const { scrollLeft, clientWidth } = tabList;
    const boxes = tabBoxes();
    let target: number;
    if (direction === 1) {
      // The first tab clipped at the end starts the view.
      const next = boxes.find(b => b.right > scrollLeft + clientWidth - TAB_EDGE);
      target = next ? next.left - TAB_EDGE : scrollLeft + clientWidth;
    } else {
      // The last tab clipped at the start ends the view.
      const prev = boxes.filter(b => b.left < scrollLeft + TAB_EDGE).at(-1);
      target = prev ? prev.right + TAB_EDGE - clientWidth : 0;
    }
    tabList.scrollTo({ left: snapTabs(target), behavior: 'smooth' });
  };
  // Keep the selected tab in view in a scrolled row, clear of the chevrons;
  // scroll only the row (scrollIntoView would also move the shell's clipped
  // ancestors).
  const revealSelectedTab = () => {
    const el = tabList?.querySelector<HTMLElement>(`[data-testid="changes-tab-${currentTab()}"]`);
    if (tabList && el) {
      const left = el.offsetLeft - tabList.offsetLeft;
      const right = left + el.offsetWidth;
      if (left < tabList.scrollLeft + TAB_EDGE) tabList.scrollLeft = snapTabs(left - TAB_EDGE);
      else if (right > tabList.scrollLeft + tabList.clientWidth - TAB_EDGE)
        tabList.scrollLeft = snapTabs(right + TAB_EDGE - tabList.clientWidth);
    }
    updateTabOverflow();
  };
  onMount(() => {
    if (!tabList || typeof ResizeObserver === 'undefined') return;
    // The row and each tab: a label or count that changes width (a web font
    // that loads, a count that appears) changes the overflow too.
    const observer = new ResizeObserver(revealSelectedTab);
    observer.observe(tabList);
    for (const tab of Array.from(tabList.children)) observer.observe(tab);
    void document.fonts?.ready.then(revealSelectedTab);
    onCleanup(() => observer.disconnect());
  });
  createEffect(on(currentTab, revealSelectedTab));
  const ledgerFor = (text: string) => splitAreqs(filterAreqs(areqs, text));
  const groupsFor = (text: string): ScopeGroup[] => {
    const data = scopeData();
    return data
      ? filterScopeGroups(
          scopeGroups(data, grouping()),
          text,
          data.kind === 'branch' ? data.branch.branch : undefined,
        )
      : [];
  };
  const milestonesFor = (text: string) => filterMilestones(milestones(), text);
  const ledger = createMemo(() => ledgerFor(filter()));
  const groups = createMemo<ScopeGroup[]>(() => groupsFor(filter()));
  // The filter box's language: the left sidebar's, over the changes' keys and
  // the values this scope has (completion of `#`, `@`, `!` and `key:`).
  const filterLanguage = createMemo(() => {
    const data = scopeData();
    const branch = data?.kind === 'branch' ? data.branch.branch : undefined;
    return changesCompletionLanguage(
      changesFilterValues([
        ...areqs.map(areqFilterItem),
        ...(data ? scopeGroups(data, grouping()) : []).map(g => groupFilterItem(g, branch)),
        ...milestones().map(milestoneFilterItem),
      ]),
    );
  });
  const shownMilestones = createMemo(() => milestonesFor(filter()));
  /** The opened document, from its branch's whole record (every milestone's files of it). */
  const openedDocument = createMemo(() => {
    const open = openDoc();
    const data = scopeData();
    if (!open || !data) return undefined;
    const branches = data.kind === 'manager' ? data.branches : [data.branch];
    const branch = open.branch
      ? branches.find(b => b.branch === open.branch)
      : branches.find(b => specDocuments(b.record.spec_files).some(d => d.key === open.key));
    const doc = branch && specDocuments(branch.record.spec_files).find(d => d.key === open.key);
    return branch && doc ? { branch, doc } : undefined;
  });

  // Refreshes can overlap (the timer, an action, a scope change); only the newest may apply.
  let refreshSeq = 0;

  async function refresh(): Promise<void> {
    const scope = props.scope;
    const seq = ++refreshSeq;
    try {
      const [list, data] = await Promise.all([
        props.api.listAreqs(),
        scope.kind === 'manager'
          ? props.api
              .managerChanges(scope.conversationId)
              .then((branches): ScopeData => ({ kind: 'manager', branches }))
          : props.api
              .sessionChanges(scope.sessionId)
              .then((branch): ScopeData => ({ kind: 'branch', branch })),
      ]);
      // The Tests and Implementation Details tabs read the scope's milestones files.
      const branches = data.kind === 'manager' ? data.branches : [data.branch];
      const reviews = props.api.milestoneReviews
        ? await props.api.milestoneReviews(branches).catch(() => [] as MilestoneReview[])
        : [];
      if (seq !== refreshSeq) return;
      setAreqs(reconcile(list.items, { key: 'key' }));
      setMilestones(reviews);
      setScopeData(data);
      setError(undefined);
      setLoaded(true);
      // RS-AREQ13: open on what needs the operator; never move a tab the operator picked.
      if (!userPickedTab()) {
        setTab(
          chooseInitialTab({
            needsApproval: splitAreqs(list.items).needsApproval.length,
            groups: scopeGroups(data, grouping()),
            milestones: reviews,
            fallback: props.renderCode ? 'code' : 'areqs',
          }),
        );
      }
    } catch (e) {
      if (seq !== refreshSeq) return;
      setError(e instanceof Error ? e.message : String(e));
      // Without the changes service the page's own diff is what there is to review.
      if (!loaded() && !userPickedTab() && props.renderCode) setTab('code');
    }
  }

  // A new scope (another session, or Manager instead of a branch) must not show the old one's data.
  createEffect(
    on(
      () => JSON.stringify(props.scope),
      () => {
        setScopeData(undefined);
        setMilestones([]);
        setLoaded(false);
        setUserPickedTab(false);
        setGrouping(DEFAULT_BRANCH_GROUPING);
        setOpenDoc(undefined);
        void refresh();
      },
      { defer: true },
    ),
  );

  onMount(() => {
    void refresh();
    const period = props.pollMs ?? CHANGES_POLL_MS;
    if (period > 0) {
      const timer = setInterval(() => {
        if (props.active && !props.active()) return;
        if (typeof document !== 'undefined' && document.hidden) return;
        void refresh();
      }, period);
      onCleanup(() => clearInterval(timer));
    }
  });

  async function sendToManager(input: ManagerCommentInput): Promise<void> {
    const send = props.api.sendToManager?.bind(props.api) ?? sendToManagerFallback;
    const result = await send(input);
    props.onCommentSent?.(result.conversationId);
  }

  const commentOnAreq = (areq: Areq, selection: SelectedRange<AreqField>, comment: string) =>
    sendToManager({
      conversationId: areq.conversationId ?? null,
      text: managerCommentText({
        target: { kind: 'areq', key: areq.key, title: areq.title, field: selection.where },
        quote: selection.quote,
        comment,
      }),
    });

  const managerConversation = () =>
    props.scope.kind === 'manager' ? props.scope.conversationId : undefined;

  const commentOnDiff = (
    group: ScopeGroup,
    selection: SelectedRange<DiffRange>,
    comment: string,
  ) => {
    const data = scopeData();
    const branch = data?.kind === 'branch' ? data.branch.branch : group.key;
    return sendToManager({
      conversationId: managerConversation() ?? null,
      text: managerCommentText({
        target: {
          kind: 'diff',
          path: selection.where.path,
          ...(selection.where.lines ? { lines: selection.where.lines } : {}),
          branch,
        },
        quote: selection.quote,
        comment,
      }),
    });
  };

  return (
    <aside
      class={`flex min-h-0 flex-col bg-surface-section text-sm ${props.class ?? ''}`}
      data-testid="changes-sidebar"
      data-scope={props.scope.kind}
    >
      <Show when={error()}>
        {message => (
          <div
            class="border-b border-bdr bg-status-error-bg px-3 py-1.5 text-xs text-status-error-text"
            role="alert"
          >
            Changes unavailable: {message()}
          </div>
        )}
      </Show>

      {/* The tab bar's height puts the filter box below it at the height of the
          left sidebar's (under its New Conversation button), so the two line up
          (the operator, 2026-11-19). */}
      <div
        class="@container flex min-h-[42px] items-end border-b border-bdr px-inset-panel"
        data-testid="changes-tab-bar"
      >
        {/* One row at every width (RSB-3): below 560 px the tabs take their short
            labels, and where even those do not fit the row scrolls sideways:
            each clipped edge is faded and carries a chevron button that
            scrolls the row, in both themes; the selected tab is kept in
            view. Tabs are as wide as their labels, not stretched across a
            wide sidebar. */}
        <div class="relative flex min-w-0 flex-1">
          <TabScrollButton side="start" show={tabOverflow().start} onClick={() => scrollTabs(-1)} />
          <TabScrollButton side="end" show={tabOverflow().end} onClick={() => scrollTabs(1)} />
          <div
            ref={tabList}
            role="tablist"
            class="-mb-px flex w-full flex-nowrap gap-x-0.5 overflow-x-auto [scrollbar-width:none] @[560px]:gap-x-1"
            style={tabListFade()}
            aria-label="Changes"
            onScroll={updateTabOverflow}
          >
            <For each={tabs}>
              {t => {
                // Each category counts under its own filter.
                const count = createMemo(() => {
                  const text = filterFor(t.id);
                  return tabCount(
                    t.id,
                    ledgerFor(text).needsApproval.length,
                    groupsFor(text),
                    milestonesFor(text),
                  );
                });
                return (
                  <button
                    type="button"
                    role="tab"
                    aria-selected={currentTab() === t.id}
                    aria-label={t.label}
                    title={t.label}
                    data-testid={`changes-tab-${t.id}`}
                    class="tab px-1.5 data-clipped:opacity-0 @[560px]:px-2"
                    onClick={() => {
                      setUserPickedTab(true);
                      setTab(t.id);
                    }}
                  >
                    <Show when={t.short !== t.label} fallback={t.label}>
                      <span class="hidden @[560px]:inline">{t.label}</span>
                      <span class="@[560px]:hidden">{t.short}</span>
                    </Show>
                    <Show when={count() > 0}>
                      {/* The Requirements count is what waits on the operator: brand-tinted. */}
                      <span
                        class={`rounded px-1 text-[11px] leading-4 font-medium tabular-nums ${
                          t.id === 'areqs'
                            ? 'bg-brand/15 text-brand'
                            : 'bg-surface-hover text-secondary'
                        }`}
                      >
                        {count()}
                      </span>
                    </Show>
                  </button>
                );
              }}
            </For>
          </div>
        </div>
      </div>

      {/* The filter box under the tab bar, the current category's own (the
          operator, 2026-11-19), as the left sidebar's history search (the same
          component); grouping is in its advanced panel. What waits on the
          operator is the task page's centre column's, above the instructions
          card. */}
      {/* No rule under it: the filter box's edge ends the header (one boundary
          per separation, Design-System.md "Borders"). */}
      <div class="p-inset-panel">
        <HistorySearch
          language={filterLanguage()}
          value={filter()}
          onChange={setFilter}
          facets={NO_FACETS}
          placeholder={filterPlaceholder(currentTab(), narrow())}
          inputLabel="Filter the changes"
          advancedLabel="Filter options"
          testId="changes-filter"
          inputTestId="changes-filter-input"
          toggleTestId="changes-filter-advanced-toggle"
          advancedPanel={panelId => (
            <ChangesFilterPanel
              id={panelId}
              scope={props.scope.kind}
              grouping={grouping()}
              onGrouping={setGrouping}
              filter={filter()}
              onFilter={setFilter}
              values={filterLanguage().candidates}
              onClear={() => setFilter('')}
            />
          )}
        />
      </div>

      {/* A CSS container: the content reflows by the sidebar's own width (1 → 2 → 3+ columns). */}
      <div class="@container min-h-0 flex-1 overflow-y-auto px-inset-panel pb-inset-panel">
        {/* The page's own Code view does not wait for the changes service. */}
        <Show
          when={loaded() || (currentTab() === 'code' && props.renderCode !== undefined)}
          fallback={<p class="p-2 text-xs text-muted">Loading changes…</p>}
        >
          <Switch>
            <Match when={currentTab() === 'areqs'}>
              <AreqsTab
                api={props.api}
                ledger={ledger()}
                groups={groups()}
                allAreqs={areqs}
                undeliveredOpen={undeliveredOpen()}
                onToggleUndelivered={() => setUndeliveredOpen(v => !v)}
                undeliveredBy={undeliveredBy()}
                onUndeliveredBy={setUndeliveredBy}
                onChanged={refresh}
                onComment={commentOnAreq}
                onSendComment={(areq, text) =>
                  sendToManager({ conversationId: areq.conversationId ?? null, text })
                }
                onOpenSession={props.onOpenSession}
              />
            </Match>
            {/* A render function, not an element: a JSX prop would be built again on
                every read, and the page's diff view loads diffs as it mounts. */}
            <Match when={currentTab() === 'code' && props.renderCode}>
              {render => (
                <div class="-m-2 flex min-h-full flex-col" data-testid="changes-code-view">
                  {render()()}
                </div>
              )}
            </Match>
            <Match when={currentTab() === 'spec' && openedDocument()}>
              {opened => (
                <SpecDocumentView
                  doc={opened().doc}
                  sessionId={opened().branch.sessionId ?? opened().branch.sessionAlias ?? undefined}
                  read={props.api.readFile?.bind(props.api)}
                  branchLabel={[opened().branch.branch, opened().branch.sessionAlias]
                    .filter(Boolean)
                    .join(' · ')}
                  filter={filter()}
                  onBack={() => setOpenDoc(undefined)}
                  onSend={text =>
                    sendToManager({ conversationId: managerConversation() ?? null, text })
                  }
                  sendDestination={
                    managerConversation() ? 'in this conversation' : 'in a new conversation'
                  }
                  {...(props.initialSpecDocument?.key === opened().doc.key
                    ? {
                        ...(props.initialSpecDocument.mode
                          ? { initialMode: props.initialSpecDocument.mode }
                          : {}),
                        ...(props.initialSpecDocument.source
                          ? { initialSourcePath: props.initialSpecDocument.source }
                          : {}),
                        ...(props.initialSpecDocument.renderer
                          ? { initialRenderer: props.initialSpecDocument.renderer }
                          : {}),
                      }
                    : {})}
                />
              )}
            </Match>
            <Match when={currentTab() !== 'areqs'}>
              <div class="space-y-4">
                <Show when={currentTab() === 'spec'}>
                  <SpecSummaries
                    groups={groups()}
                    onOpen={(group, doc) =>
                      setOpenDoc({
                        ...(group.branch ? { branch: group.branch.branch } : {}),
                        key: doc.key,
                      })
                    }
                  />
                </Show>
                <Show when={currentTab() === 'tests'}>
                  <TestsByMilestone milestones={shownMilestones()} onOpenFile={props.onOpenFile} />
                </Show>
                <Show when={currentTab() === 'implementation'}>
                  <ImplementationByMilestone
                    milestones={shownMilestones()}
                    onOpenFile={props.onOpenFile}
                  />
                </Show>
                <FilesTab
                  tab={currentTab()}
                  groups={groups()}
                  onComment={commentOnDiff}
                  commentDestination={
                    managerConversation() ? 'in this conversation' : 'in a new conversation'
                  }
                  {...(currentTab() === 'code' ? {} : { heading: 'Changed files' })}
                />
              </div>
            </Match>
          </Switch>
        </Show>
      </div>
    </aside>
  );
}

/**
 * The filter box's placeholder for a category: "Filter requirements… Type ? for
 * help"; a narrow sidebar shortens the noun, never the help (RSB-6).
 */
function filterPlaceholder(tab: SidebarTabId, narrow = false): string {
  const what: Record<SidebarTabId, string> = {
    areqs: narrow ? 'reqs' : 'requirements',
    spec: 'specs',
    implementation: narrow ? 'details' : 'implementation details',
    tests: 'tests',
    code: 'code',
  };
  return `Filter ${what[tab]}… Type ? for help`;
}

function tabCount(
  tab: SidebarTabId,
  needsApproval: number,
  groups: readonly ScopeGroup[],
  milestones: readonly MilestoneReview[],
): number {
  if (tab === 'areqs') {
    return needsApproval + groups.reduce((n, g) => n + g.record.areq_changes.length, 0);
  }
  if (tab === 'tests') {
    const entries = milestones.reduce((n, m) => n + m.verifications.length, 0);
    if (entries > 0) return entries;
  }
  if (tab === 'implementation') {
    const described = milestones.filter(
      m => m.implementationDetails !== '' || m.keySourceFiles.length > 0,
    ).length;
    if (described > 0) return described;
  }
  return groups.reduce((n, g) => n + filesForTab(g.record, tab).length, 0);
}

/** An AREQ change kind's tone of the shared `.chip`: the word and a tone (RSB-20). */
const CHANGE_CHIP: Record<AreqChangeKind, string> = {
  added: 'chip-success',
  modified: 'chip-brand',
  removed: 'chip-error',
};

function FileLink(props: { path: string; onOpenFile: ((path: string) => void) | undefined }) {
  return (
    <Show
      when={props.onOpenFile}
      fallback={<span class="truncate font-mono text-[11px] text-muted">{props.path}</span>}
    >
      {open => (
        <button
          type="button"
          class="truncate text-left font-mono text-[11px] text-brand/80 hover:text-brand hover:underline"
          onClick={() => open()(props.path)}
        >
          {props.path}
        </button>
      )}
    </Show>
  );
}

/**
 * RS-AREQ3 and the summaries: one card per spec document (a feature catalog's
 * files are one document), the specialized ones first, each opening its
 * renderer (SSR-AREQ2, SSR-AREQ4).
 */
function SpecSummaries(props: {
  groups: readonly ScopeGroup[];
  onOpen: (group: ScopeGroup, doc: SpecDocument) => void;
}): JSX.Element {
  const rows = createMemo(() =>
    props.groups.flatMap(g => {
      const summaries = new Map(specFileSummaries(g.record).map(s => [s.file.path, s]));
      return specDocuments(g.record.spec_files).map(doc => {
        const files = doc.files.map(f => summaries.get(f.path)).filter(s => s !== undefined);
        const single = doc.files.length === 1 && doc.key === doc.files[0]!.path;
        return {
          group: g,
          doc,
          summary: single ? (files[0]?.summary ?? '') : documentFileSummary(doc),
          areqs: files.flatMap(s => s.areqs),
          wideBlastRadius: files.some(s => s.wideBlastRadius),
        };
      });
    }),
  );
  return (
    <Show when={rows().length > 0}>
      <section data-testid="spec-summaries" aria-label="Spec changes">
        <SectionHeading count={rows().length}>Spec changes</SectionHeading>
        <ul class={PROSE_CARD_GRID}>
          <For each={rows()}>
            {row => {
              const specialized = () => hasSpecializedRenderer(row.doc.kind);
              return (
                <li
                  class={`${SIDEBAR_CARD} min-w-0`}
                  data-testid={`spec-summary-${row.group.key}-${row.doc.key}`}
                  data-kind={row.doc.kind}
                >
                  {/* The whole card opens the document; its path is the title (RSB-24). */}
                  <button
                    type="button"
                    class="block w-full min-w-0 rounded-lg px-2.5 py-2 text-left hover:bg-surface-hover/50 focus-visible:outline-2 focus-visible:outline-brand-primary"
                    data-testid={`spec-open-${row.doc.key}`}
                    aria-label={`Open ${row.doc.key}`}
                    onClick={() => props.onOpen(row.group, row.doc)}
                  >
                    <span class="flex min-w-0 items-center gap-2">
                      <span
                        class="min-w-0 flex-1 truncate font-mono text-xs font-medium text-heading"
                        title={row.doc.key}
                      >
                        {row.doc.key}
                      </span>
                      <span class="flex-none text-[11px] text-brand" aria-hidden="true">
                        Open ›
                      </span>
                    </span>
                    <span class="mt-0.5 flex min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5">
                      <Show when={specialized()}>
                        <span class="chip chip-brand">{rendererFor(row.doc.kind).label}</span>
                      </Show>
                      <Show when={row.wideBlastRadius}>
                        <span class="chip chip-warning">wide blast radius</span>
                      </Show>
                      <span class="min-w-0 truncate text-[11px] text-muted">{row.group.label}</span>
                    </span>
                    <span class="mt-1 block text-xs text-secondary">{row.summary}</span>
                    <Show when={row.areqs.length > 0}>
                      <span class="mt-1 flex flex-wrap gap-1">
                        <For each={row.areqs}>
                          {a => (
                            <span
                              class="inline-flex items-center gap-1 whitespace-nowrap font-mono text-[11px] text-secondary"
                              data-testid={`spec-areq-${a.id}`}
                            >
                              <span class={`chip ${CHANGE_CHIP[a.change]}`}>{a.change}</span> {a.id}
                            </span>
                          )}
                        </For>
                      </span>
                    </Show>
                  </button>
                </li>
              );
            }}
          </For>
        </ul>
      </section>
    </Show>
  );
}

/** RS-AREQ5: each milestone's Verification entries, failing first. */
function TestsByMilestone(props: {
  milestones: readonly MilestoneReview[];
  onOpenFile: ((path: string) => void) | undefined;
}): JSX.Element {
  const withTests = createMemo(() => props.milestones.filter(m => m.verifications.length > 0));
  const counts = createMemo(() => verificationCounts(withTests()));
  return (
    <Show when={withTests().length > 0}>
      <section data-testid="tests-by-milestone" aria-label="Tests by milestone">
        <SectionHeading count={counts().passing + counts().failing + counts().pending}>
          Verification
        </SectionHeading>
        <p class="mb-2 text-[11px] text-muted" data-testid="tests-counts">
          {counts().failing} failing · {counts().pending} pending · {counts().passing} passing
          <Show when={counts().added > 0}> · {counts().added} added by these changes</Show>
        </p>
        <div class={CARD_GRID}>
          <For each={withTests()}>
            {m => (
              <div class={`${SIDEBAR_CARD} min-w-0 p-2.5`} data-testid={`tests-milestone-${m.id}`}>
                <h4 class="mb-1 flex items-center gap-2 text-xs text-heading">
                  <span class="font-mono text-muted">{m.id}</span>
                  <span class="min-w-0 flex-1 truncate">{m.title}</span>
                </h4>
                <ul class="space-y-1">
                  <For each={sortVerifications(m.verifications)}>
                    {v => (
                      <li class="text-xs" data-testid="verification-entry" data-status={v.status}>
                        <div class="flex items-center gap-1.5">
                          <span
                            class={`h-2 w-2 flex-none rounded-full ${STATUS_DOT_CLASS[statusTone(v.status)]}`}
                            aria-hidden="true"
                          />
                          <span class="min-w-0 flex-1 truncate text-primary">{v.name}</span>
                          <Show when={v.added}>
                            <span class="chip chip-brand">added</span>
                          </Show>
                          <StatusChip status={v.status} />
                        </div>
                        <Show when={v.description}>
                          <p class="ml-3.5 text-[11px] text-muted">{v.description}</p>
                        </Show>
                        <Show when={v.file}>
                          {file => (
                            <div class="ml-3.5 flex min-w-0">
                              <FileLink path={file()} onOpenFile={props.onOpenFile} />
                            </div>
                          )}
                        </Show>
                      </li>
                    )}
                  </For>
                </ul>
              </div>
            )}
          </For>
        </div>
      </section>
    </Show>
  );
}

/** A milestone's or a check's status as the shared chip in its tone, in words (`In progress`). */
function StatusChip(props: { status: string }): JSX.Element {
  const label = () => {
    const words = props.status.replace(/[_-]+/g, ' ').trim();
    return words.charAt(0).toUpperCase() + words.slice(1);
  };
  return <span class={`flex-none ${STATUS_PILL_CLASS[statusTone(props.status)]}`}>{label()}</span>;
}

/** RS-AREQ6: each milestone's Implementation Details as written, and its Key Source Files. */
function ImplementationByMilestone(props: {
  milestones: readonly MilestoneReview[];
  onOpenFile: ((path: string) => void) | undefined;
}): JSX.Element {
  const described = createMemo(() =>
    props.milestones.filter(m => m.implementationDetails !== '' || m.keySourceFiles.length > 0),
  );
  return (
    <Show when={described().length > 0}>
      <section data-testid="implementation-by-milestone" aria-label="Implementation details">
        <SectionHeading count={described().length}>Implementation details</SectionHeading>
        <div class={PROSE_CARD_GRID}>
          <For each={described()}>
            {m => (
              <article
                class={`${SIDEBAR_CARD} min-w-0 p-2.5`}
                data-testid={`implementation-milestone-${m.id}`}
              >
                <h4 class="mb-1 flex items-center gap-2 text-xs text-heading">
                  <span class="font-mono text-muted">{m.id}</span>
                  <span class="min-w-0 flex-1 truncate">{m.title}</span>
                  <StatusChip status={m.status} />
                </h4>
                <Show when={m.implementationDetails}>
                  {/* The source's paragraphs, reflowed (a plan file is hard-wrapped). */}
                  <Markdown
                    source={m.implementationDetails}
                    reflow
                    class="[--content-prose-size:0.75rem]"
                    testId={`implementation-details-${m.id}`}
                  />
                </Show>
                <Show when={m.keySourceFiles.length > 0}>
                  <h5 class="mt-2 text-[11px] font-semibold uppercase text-muted">
                    Key source files
                  </h5>
                  <ul class="flex flex-col">
                    <For each={m.keySourceFiles}>
                      {path => (
                        <li class="flex min-w-0">
                          <FileLink path={path} onOpenFile={props.onOpenFile} />
                        </li>
                      )}
                    </For>
                  </ul>
                </Show>
              </article>
            )}
          </For>
        </div>
      </section>
    </Show>
  );
}

const NO_FACETS = emptyHistoryFacets();

/**
 * The filter box's advanced panel: how a branch's changes are grouped (per
 * milestone or per commit, once the tab bar's dropdown), and Clear.
 */
function ChangesFilterPanel(props: {
  id: string;
  scope: ChangesScope['kind'];
  grouping: BranchGrouping;
  onGrouping: (grouping: BranchGrouping) => void;
  filter: string;
  onFilter: (text: string) => void;
  /** The values the scope has per key (the completion's). */
  values: (key: string, text: string) => { value: string }[];
  onClear: () => void;
}): JSX.Element {
  // The panel edits the same terms as the box (`status:`, `branch:`).
  const chosen = (key: string) => {
    const clause = parseChangesQuery(props.filter).clauses.find(c => c.key === key && !c.negated);
    return clause?.values[0] ?? '';
  };
  const termSelect = (key: 'status' | 'branch', label: string) => (
    <AdvancedPanelSection title={label}>
      <select
        data-testid={`changes-filter-${key}`}
        aria-label={`Filter by ${key}`}
        class="h-7 w-full min-w-0 pl-2 text-xs"
        value={chosen(key)}
        onChange={e =>
          props.onFilter(
            replaceFilterKey(
              props.filter,
              CHANGES_FILTER_SPEC,
              key,
              e.currentTarget.value ? [e.currentTarget.value] : [],
            ),
          )
        }
      >
        <option value="">Any</option>
        <For each={props.values(key, props.filter)}>
          {v => <option value={v.value}>{v.value}</option>}
        </For>
      </select>
    </AdvancedPanelSection>
  );
  return (
    <div id={props.id} class={ADVANCED_PANEL_FRAME} data-testid="changes-filter-panel">
      <AdvancedPanelSection title="Group by">
        <Show
          when={props.scope === 'branch'}
          fallback={<span class="text-xs text-secondary">Branch (the Manager's scope)</span>}
        >
          <AdvancedPanelSegmented
            name="Group changes by"
            testIdPrefix="changes-grouping"
            options={[
              { value: 'milestone', label: 'Milestone' },
              { value: 'commit', label: 'Commit' },
            ]}
            selected={props.grouping}
            onSelect={props.onGrouping}
          />
        </Show>
      </AdvancedPanelSection>
      {termSelect('status', 'Status (!)')}
      {termSelect('branch', 'Branch (#)')}
      <p class="text-[11px] text-muted">
        Type ? for the keys; #branch, @agent, !status; - excludes.
      </p>
      <AdvancedPanelClear
        testId="changes-filter-clear"
        disabled={props.filter === ''}
        onClick={props.onClear}
      />
    </div>
  );
}

/** Every card or chip grid of the sidebar: one gutter, one set of columns (Design-System.md, "Insets and gutters"). */
const CARD_GRID =
  'grid grid-cols-1 gap-gutter-grid @xl:grid-cols-2 @4xl:grid-cols-3 @7xl:grid-cols-4';
/** The prose cards' grid: columns of at least --card-min, one below --card-split (app.css). */
const PROSE_CARD_GRID = 'prose-card-grid';

function SectionHeading(props: { children: JSX.Element; count: number }): JSX.Element {
  return (
    <h3 class={`mb-1.5 ${SIDEBAR_HEADING}`}>
      {props.children}
      <span class="ml-1 text-muted">{props.count}</span>
    </h3>
  );
}

function AreqsTab(props: {
  api: ChangesApi;
  ledger: { needsApproval: Areq[]; undelivered: Areq[] };
  groups: readonly ScopeGroup[];
  allAreqs: readonly Areq[];
  undeliveredOpen: boolean;
  onToggleUndelivered: () => void;
  undeliveredBy: UndeliveredGrouping;
  onUndeliveredBy: (by: UndeliveredGrouping) => void;
  onChanged: () => Promise<void>;
  onComment: NonNullable<AreqCardProps['onComment']>;
  onSendComment: NonNullable<AreqCardProps['onSendComment']>;
  onOpenSession: ((id: string) => void) | undefined;
}): JSX.Element {
  const inScope = createMemo(() =>
    props.groups.flatMap(g =>
      areqsInScope(g.record, props.allAreqs).map(scoped => ({ group: g, scoped })),
    ),
  );
  const card = (areq: Areq) => (
    <AreqCard
      areq={areq}
      api={props.api}
      onChanged={props.onChanged}
      onComment={props.onComment}
      onSendComment={props.onSendComment}
      onOpenSession={props.onOpenSession}
    />
  );

  return (
    <div class="space-y-4">
      <section data-testid="areqs-needs-approval" aria-label="Needs your approval">
        <SectionHeading count={props.ledger.needsApproval.length}>
          Needs your approval
        </SectionHeading>
        <Show
          when={props.ledger.needsApproval.length > 0}
          fallback={<p class="text-xs text-muted">No AREQ is waiting for your approval.</p>}
        >
          <div class={PROSE_CARD_GRID}>
            <For each={props.ledger.needsApproval}>{card}</For>
          </div>
        </Show>
      </section>

      <section data-testid="areqs-in-scope" aria-label="In this scope">
        <SectionHeading count={inScope().length}>In this scope</SectionHeading>
        <Show
          when={inScope().length > 0}
          fallback={<p class="text-xs text-muted">No AREQ changes in this scope.</p>}
        >
          {/* The approval cards' grid and gutter, so their columns line up;
              tonal rows, no frame (Design-System.md, "Borders"). */}
          <ul class={PROSE_CARD_GRID}>
            <For each={inScope()}>
              {({ group, scoped }) => (
                <li
                  class="min-w-0 rounded-lg bg-surface-elevated px-inset-card py-1"
                  data-testid={`areq-scope-${group.key}-${scoped.id}`}
                >
                  <div class="flex items-center gap-2 text-xs">
                    <span class={`chip ${CHANGE_CHIP[scoped.change]}`}>{scoped.change}</span>
                    {/* An id never breaks at its hyphens; the title truncates instead. */}
                    <span class="flex-none whitespace-nowrap font-mono text-heading">
                      {scoped.id}
                    </span>
                    <Show when={scoped.areq}>
                      {a => <span class="min-w-0 truncate text-secondary">{a().title}</span>}
                    </Show>
                  </div>
                  <div class="flex min-w-0 gap-2 font-mono text-[11px] text-muted">
                    <span class="min-w-0 flex-1 truncate" title={scoped.path}>
                      {scoped.path}
                    </span>
                    <span class="min-w-0 max-w-[45%] truncate" title={group.label}>
                      {group.label}
                    </span>
                  </div>
                </li>
              )}
            </For>
          </ul>
        </Show>
      </section>

      <section data-testid="areqs-undelivered-section" aria-label="Undelivered">
        <div class="flex items-center gap-2">
          <button
            type="button"
            class="flex-1 text-left text-xs font-semibold uppercase tracking-wide text-secondary hover:text-heading"
            data-testid="areqs-undelivered-toggle"
            aria-expanded={props.undeliveredOpen}
            onClick={props.onToggleUndelivered}
          >
            {props.undeliveredOpen ? '▾' : '▸'} Undelivered
            <span class="ml-1 text-muted">{props.ledger.undelivered.length}</span>
          </button>
          <Show when={props.undeliveredOpen}>
            <select
              data-testid="areqs-undelivered-grouping"
              aria-label="Group undelivered by"
              class="h-6 rounded border border-bdr-interactive bg-surface-input px-1 text-xs text-secondary"
              value={props.undeliveredBy}
              onChange={e => props.onUndeliveredBy(e.currentTarget.value as UndeliveredGrouping)}
            >
              <option value="stage">By stage</option>
              <option value="initiative">By initiative</option>
            </select>
          </Show>
        </div>
        <Show when={props.undeliveredOpen}>
          <div class="mt-2 space-y-3" data-testid="areqs-undelivered">
            <For each={undeliveredGroups(props.ledger.undelivered, props.undeliveredBy)}>
              {g => (
                <div>
                  <h4 class="mb-1 text-[11px] font-medium text-muted">
                    {g.key === ''
                      ? 'No initiative'
                      : props.undeliveredBy === 'stage'
                        ? stageLabel(g.key as Areq['stage'])
                        : g.key}
                    <span class="ml-1">{g.items.length}</span>
                  </h4>
                  <div class={PROSE_CARD_GRID}>
                    <For each={g.items}>{card}</For>
                  </div>
                </div>
              )}
            </For>
          </div>
        </Show>
      </section>
    </div>
  );
}

function FilesTab(props: {
  tab: SidebarTabId;
  groups: readonly ScopeGroup[];
  onComment: (
    group: ScopeGroup,
    selection: SelectedRange<DiffRange>,
    comment: string,
  ) => Promise<void>;
  commentDestination: string;
  /** A heading over the groups (the categories that show milestone data above them). */
  heading?: string;
}): JSX.Element {
  const visible = createMemo(() =>
    props.groups.filter(
      g => filesForTab(g.record, props.tab).length > 0 || wide(g.record).length > 0,
    ),
  );

  function wide(record: ReviewRecord): FileChange[] {
    return props.tab === 'spec' ? record.wide_blast_radius : [];
  }

  return (
    <Show
      when={visible().length > 0}
      fallback={<p class="p-2 text-xs text-muted">No changes in this category.</p>}
    >
      <div class="space-y-3">
        <Show when={props.heading}>
          {heading => (
            <SectionHeading
              count={visible().reduce((n, g) => n + filesForTab(g.record, props.tab).length, 0)}
            >
              {heading()}
            </SectionHeading>
          )}
        </Show>
        <For each={visible()}>
          {g => {
            const files = createMemo(() =>
              uniqueFiles([...filesForTab(g.record, props.tab), ...wide(g.record)]),
            );
            const patches = createMemo(() => new Map(files().map(f => [f.path, f.patch ?? ''])));
            return (
              <ChangedFilesPanel
                testId={`scope-group-${g.key}`}
                // The AREQ cards' surface (one card style: the structural hairline).
                class={`overflow-hidden ${SIDEBAR_CARD}`}
                title={g.label}
                subtitle={g.subtitle}
                {...(g.stageLabel ? { status: g.stageLabel } : {})}
                files={files().map(toModifiedFile)}
                diffFor={path => patches().get(path) ?? ''}
                onComment={(selection, comment) => props.onComment(g, selection, comment)}
                commentDestination={props.commentDestination}
                notice={
                  <Show when={wide(g.record).length > 0}>
                    <div class="border-b border-bdr-subtle bg-[color-mix(in_oklab,var(--status-warning)_8%,transparent)] px-3 py-1.5">
                      <span class="chip chip-warning">Wide blast radius</span>
                      <For each={wide(g.record)}>
                        {f => (
                          <div class="truncate font-mono text-[11px] text-secondary">{f.path}</div>
                        )}
                      </For>
                    </div>
                  </Show>
                }
              />
            );
          }}
        </For>
      </div>
    </Show>
  );
}

export type { BranchChanges };
export default ChangesSidebar;

/** A chevron over a clipped end of the tab row: it scrolls the row (RSB-3). */
/** The room a tab-row chevron takes at an overflowing edge (24 px and a gap). */
const TAB_EDGE = 32;

function TabScrollButton(props: { side: 'start' | 'end'; show: boolean; onClick: () => void }) {
  return (
    <Show when={props.show}>
      <button
        type="button"
        tabIndex={-1}
        aria-label={props.side === 'start' ? 'Scroll tabs left' : 'Scroll tabs right'}
        title="More tabs"
        data-testid={`changes-tab-scroll-${props.side}`}
        class={`absolute bottom-1 z-10 flex h-6 w-6 items-center justify-center rounded-md border border-bdr-interactive bg-surface-section text-secondary hover:bg-surface-hover hover:text-heading ${
          props.side === 'start' ? 'left-0' : 'right-0'
        }`}
        onClick={() => props.onClick()}
      >
        <svg
          class="h-3.5 w-3.5"
          fill="none"
          stroke="currentColor"
          viewBox="0 0 24 24"
          aria-hidden="true"
        >
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d={props.side === 'start' ? 'M15 18l-6-6 6-6' : 'M9 6l6 6-6 6'}
          />
        </svg>
      </button>
    </Show>
  );
}
