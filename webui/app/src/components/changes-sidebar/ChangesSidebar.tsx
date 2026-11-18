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
  Show,
  createEffect,
  createMemo,
  createSignal,
  on,
  onCleanup,
  onMount,
  type JSX,
} from 'solid-js';
import { createStore, reconcile } from 'solid-js/store';

import type {
  Areq,
  BranchChanges,
  ChangesApi,
  ChangesScope,
  FileChange,
  ManagerCommentInput,
  ManagerCommentResult,
  NeedsYouItem,
  ReviewRecord,
} from './changes-api';
import {
  CHANGES_POLL_MS,
  DEFAULT_BRANCH_GROUPING,
  DEFAULT_UNDELIVERED_GROUPING,
  KEEP_IMPLEMENTATION_DETAILS_TAB,
  UNDELIVERED_COLLAPSED_BY_DEFAULT,
  type BranchGrouping,
  type UndeliveredGrouping,
} from './changes-config';
import { AreqCard, type AreqCardProps, type AreqField } from './AreqCard';
import { ChangedFilesPanel, type DiffRange } from './ChangedFilesPanel';
import { resolveChangesApi } from './changes-client';
import type { SelectedRange } from './SelectionComment';
import {
  areqsInScope,
  chooseInitialTab,
  filesForTab,
  managerCommentText,
  scopeGroups,
  sidebarTabs,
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
  /** Opens the Manager conversation an AREQ came from. */
  onOpenConversation?: (conversationId: string) => void;
  /** Opens a session (a "Needs you" item, a session working on an AREQ). */
  onOpenSession?: (sessionId: string) => void;
  /** A range comment reached the Manager, in this conversation. */
  onCommentSent?: (conversationId: string) => void;
  /** The tab to open on instead of RS-AREQ13's choice (Storybook). */
  initialTab?: SidebarTabId;
  /** Opens the Undelivered block (Storybook). */
  initialUndeliveredOpen?: boolean;
  class?: string;
}

/** Wrapper clients without `sendToManager` post through the REST routes directly. */
function sendToManagerFallback(input: ManagerCommentInput): Promise<ManagerCommentResult> {
  const send = resolveChangesApi('?mock=0').sendToManager;
  if (!send) return Promise.reject(new Error('Sending to the Manager is not available'));
  return send(input);
}

export function ChangesSidebar(props: ChangesSidebarProps): JSX.Element {
  // A store reconciled by id keeps each AREQ's object identity across polls, so a card's
  // open inline editor and its draft survive the 5 s refresh.
  const [areqs, setAreqs] = createStore<Areq[]>([]);
  const [scopeData, setScopeData] = createSignal<ScopeData | undefined>();
  const [needsYou, setNeedsYou] = createSignal<NeedsYouItem[]>([]);
  const [error, setError] = createSignal<string | undefined>();
  const [loaded, setLoaded] = createSignal(false);
  const [tab, setTab] = createSignal<SidebarTabId | undefined>(props.initialTab);
  const [userPickedTab, setUserPickedTab] = createSignal(props.initialTab !== undefined);
  const [grouping, setGrouping] = createSignal<BranchGrouping>(DEFAULT_BRANCH_GROUPING);
  const [undeliveredOpen, setUndeliveredOpen] = createSignal(
    props.initialUndeliveredOpen ?? !UNDELIVERED_COLLAPSED_BY_DEFAULT,
  );
  const [undeliveredBy, setUndeliveredBy] = createSignal<UndeliveredGrouping>(
    DEFAULT_UNDELIVERED_GROUPING,
  );

  const tabs = sidebarTabs({ keepImplementationDetails: KEEP_IMPLEMENTATION_DETAILS_TAB });
  const ledger = createMemo(() => splitAreqs(areqs));
  const groups = createMemo<ScopeGroup[]>(() => {
    const data = scopeData();
    return data ? scopeGroups(data, grouping()) : [];
  });

  // Refreshes can overlap (the timer, an action, a scope change); only the newest may apply.
  let refreshSeq = 0;

  async function refresh(): Promise<void> {
    const scope = props.scope;
    const seq = ++refreshSeq;
    try {
      const [list, data, needs] = await Promise.all([
        props.api.listAreqs(),
        scope.kind === 'manager'
          ? props.api
              .managerChanges(scope.conversationId)
              .then((branches): ScopeData => ({ kind: 'manager', branches }))
          : props.api
              .sessionChanges(scope.sessionId)
              .then((branch): ScopeData => ({ kind: 'branch', branch })),
        props.api.needsYou(scope).catch(() => [] as NeedsYouItem[]),
      ]);
      if (seq !== refreshSeq) return;
      setAreqs(reconcile(list.items, { key: 'key' }));
      setScopeData(data);
      setNeedsYou(needs);
      setError(undefined);
      setLoaded(true);
      // RS-AREQ13: open on what needs the operator; never move a tab the operator picked.
      if (!userPickedTab()) {
        setTab(
          chooseInitialTab({
            needsApproval: splitAreqs(list.items).needsApproval.length,
            groups: scopeGroups(data, grouping()),
          }),
        );
      }
    } catch (e) {
      if (seq === refreshSeq) setError(e instanceof Error ? e.message : String(e));
    }
  }

  // A new scope (another session, or Manager instead of a branch) must not show the old one's data.
  createEffect(
    on(
      () => JSON.stringify(props.scope),
      () => {
        setScopeData(undefined);
        setNeedsYou([]);
        setLoaded(false);
        setUserPickedTab(false);
        setGrouping(DEFAULT_BRANCH_GROUPING);
        void refresh();
      },
      { defer: true },
    ),
  );

  onMount(() => {
    void refresh();
    const period = props.pollMs ?? CHANGES_POLL_MS;
    if (period > 0) {
      const timer = setInterval(() => void refresh(), period);
      onCleanup(() => clearInterval(timer));
    }
  });

  const currentTab = () => tab() ?? 'areqs';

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
      class={`flex min-h-0 flex-col bg-surface-card text-sm ${props.class ?? ''}`}
      data-testid="changes-sidebar"
      data-scope={props.scope.kind}
    >
      <Show when={error()}>
        {message => (
          <div
            class="border-b border-bdr bg-red-500/10 px-3 py-1.5 text-xs text-red-400"
            role="alert"
          >
            Changes unavailable: {message()}
          </div>
        )}
      </Show>

      <NeedsYouStrip items={needsYou()} onOpenSession={props.onOpenSession} />

      <div class="flex items-center gap-2 border-b border-bdr px-2 pt-1">
        <div role="tablist" class="flex min-w-0 flex-1 flex-wrap gap-x-1" aria-label="Changes">
          <For each={tabs}>
            {t => {
              const count = () => tabCount(t.id, ledger().needsApproval.length, groups());
              return (
                <button
                  type="button"
                  role="tab"
                  aria-selected={currentTab() === t.id}
                  data-testid={`changes-tab-${t.id}`}
                  class={`border-b-2 px-2 py-1 text-xs ${
                    currentTab() === t.id
                      ? 'border-brand font-medium text-heading'
                      : 'border-transparent text-secondary hover:text-heading'
                  }`}
                  onClick={() => {
                    setUserPickedTab(true);
                    setTab(t.id);
                  }}
                >
                  {t.label}
                  <Show when={count() > 0}>
                    <span class="ml-1 rounded bg-surface-hover px-1 text-[10px] text-muted">
                      {count()}
                    </span>
                  </Show>
                </button>
              );
            }}
          </For>
        </div>
        <Show when={props.scope.kind === 'branch'}>
          <select
            data-testid="changes-grouping"
            aria-label="Group changes by"
            class="rounded border border-bdr bg-surface-page px-1 py-0.5 text-xs text-secondary"
            value={grouping()}
            onChange={e => setGrouping(e.currentTarget.value as BranchGrouping)}
          >
            <option value="milestone">Per milestone</option>
            <option value="commit">Per commit</option>
          </select>
        </Show>
      </div>

      {/* A CSS container: the content reflows by the sidebar's own width (1 → 2 → 3+ columns). */}
      <div class="@container min-h-0 flex-1 overflow-y-auto p-2">
        <Show when={loaded()} fallback={<p class="p-2 text-xs text-muted">Loading changes…</p>}>
          <Show
            when={currentTab() === 'areqs'}
            fallback={
              <FilesTab
                tab={currentTab()}
                groups={groups()}
                onComment={commentOnDiff}
                commentDestination={
                  managerConversation() ? 'in this conversation' : 'in a new conversation'
                }
              />
            }
          >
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
              onOpenConversation={props.onOpenConversation}
              onOpenSession={props.onOpenSession}
            />
          </Show>
        </Show>
      </div>
    </aside>
  );
}

function tabCount(tab: SidebarTabId, needsApproval: number, groups: readonly ScopeGroup[]): number {
  if (tab === 'areqs') {
    return needsApproval + groups.reduce((n, g) => n + g.record.areq_changes.length, 0);
  }
  return groups.reduce((n, g) => n + filesForTab(g.record, tab).length, 0);
}

function NeedsYouStrip(props: {
  items: readonly NeedsYouItem[];
  onOpenSession: ((sessionId: string) => void) | undefined;
}): JSX.Element {
  return (
    <Show when={props.items.length > 0}>
      <section
        class="border-b border-amber-500/40 bg-amber-500/10 px-3 py-2"
        data-testid="needs-you-strip"
        aria-label="Needs you"
      >
        <h3 class="mb-1 text-xs font-semibold uppercase tracking-wide text-amber-400">Needs you</h3>
        <ul class="space-y-1">
          <For each={props.items}>
            {item => (
              <li class="flex items-start gap-2 text-xs">
                <span class="rounded bg-amber-500/20 px-1 text-[10px] uppercase text-amber-300">
                  {item.kind}
                </span>
                <button
                  type="button"
                  class="min-w-0 flex-1 text-left text-heading hover:text-brand"
                  onClick={() => props.onOpenSession?.(item.sessionId)}
                >
                  <span class="block truncate">{item.title}</span>
                  <Show when={item.question}>
                    <span class="block truncate text-muted">{item.question}</span>
                  </Show>
                </button>
                <span class="text-muted">{item.sessionAlias ?? item.sessionId}</span>
              </li>
            )}
          </For>
        </ul>
      </section>
    </Show>
  );
}

const CARD_GRID = 'grid grid-cols-1 gap-2 @xl:grid-cols-2 @4xl:grid-cols-3 @7xl:grid-cols-4';

function SectionHeading(props: { children: JSX.Element; count: number }): JSX.Element {
  return (
    <h3 class="mb-1.5 text-xs font-semibold uppercase tracking-wide text-secondary">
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
  onOpenConversation: ((id: string) => void) | undefined;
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
      onOpenConversation={props.onOpenConversation}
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
          <div class={CARD_GRID}>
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
          <ul class="grid grid-cols-1 gap-1 @xl:grid-cols-2 @4xl:grid-cols-3 @7xl:grid-cols-4">
            <For each={inScope()}>
              {({ group, scoped }) => (
                <li
                  class="min-w-0 rounded border border-bdr-subtle bg-surface-page px-2 py-1"
                  data-testid={`areq-scope-${group.key}-${scoped.id}`}
                >
                  <div class="flex items-center gap-2 text-xs">
                    <span class="rounded bg-surface-hover px-1 text-[10px] uppercase text-muted">
                      {scoped.change}
                    </span>
                    <span class="font-mono text-heading">{scoped.id}</span>
                    <Show when={scoped.areq}>
                      {a => <span class="min-w-0 truncate text-secondary">{a().title}</span>}
                    </Show>
                  </div>
                  <div class="flex gap-2 font-mono text-[11px] text-muted">
                    <span class="min-w-0 flex-1 truncate">{scoped.path}</span>
                    <span class="flex-none truncate">{group.label}</span>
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
              class="rounded border border-bdr bg-surface-page px-1 py-0.5 text-xs text-secondary"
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
                  <div class={CARD_GRID}>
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
        <For each={visible()}>
          {g => {
            const files = createMemo(() =>
              uniqueFiles([...filesForTab(g.record, props.tab), ...wide(g.record)]),
            );
            const patches = createMemo(() => new Map(files().map(f => [f.path, f.patch ?? ''])));
            return (
              <ChangedFilesPanel
                testId={`scope-group-${g.key}`}
                class="overflow-hidden rounded-lg border border-bdr-subtle"
                title={g.label}
                subtitle={g.subtitle}
                {...(g.stageLabel ? { status: g.stageLabel } : {})}
                files={files().map(toModifiedFile)}
                diffFor={path => patches().get(path) ?? ''}
                onComment={(selection, comment) => props.onComment(g, selection, comment)}
                commentDestination={props.commentDestination}
                notice={
                  <Show when={wide(g.record).length > 0}>
                    <div class="border-b border-bdr-subtle bg-amber-500/5 px-3 py-1">
                      <div class="text-[10px] font-semibold uppercase text-amber-400">
                        Wide blast radius
                      </div>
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
