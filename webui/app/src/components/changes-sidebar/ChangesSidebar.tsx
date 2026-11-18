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
import {
  ageInStage,
  areqsInScope,
  chooseInitialTab,
  filesForTab,
  scopeGroups,
  sidebarTabs,
  splitAreqs,
  stageLabel,
  undeliveredGroups,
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
  class?: string;
}

const BTN =
  'rounded border border-bdr px-2 py-0.5 text-xs text-secondary transition-colors hover:border-cyan-500/50 hover:text-brand disabled:opacity-50';
const BTN_PRIMARY =
  'rounded border border-cyan-500/60 bg-cyan-500/10 px-2 py-0.5 text-xs font-medium text-brand transition-colors hover:bg-cyan-500/20 disabled:opacity-50';

export function ChangesSidebar(props: ChangesSidebarProps): JSX.Element {
  // A store reconciled by id keeps each AREQ's object identity across polls, so a card's
  // open Reword editor, draft and reject reason survive the 5 s refresh.
  const [areqs, setAreqs] = createStore<Areq[]>([]);
  const [scopeData, setScopeData] = createSignal<ScopeData | undefined>();
  const [needsYou, setNeedsYou] = createSignal<NeedsYouItem[]>([]);
  const [error, setError] = createSignal<string | undefined>();
  const [loaded, setLoaded] = createSignal(false);
  const [tab, setTab] = createSignal<SidebarTabId | undefined>();
  const [userPickedTab, setUserPickedTab] = createSignal(false);
  const [grouping, setGrouping] = createSignal<BranchGrouping>(DEFAULT_BRANCH_GROUPING);
  const [undeliveredOpen, setUndeliveredOpen] = createSignal(!UNDELIVERED_COLLAPSED_BY_DEFAULT);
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

      <div class="min-h-0 flex-1 overflow-y-auto p-2">
        <Show when={loaded()} fallback={<p class="p-2 text-xs text-muted">Loading changes…</p>}>
          <Show
            when={currentTab() === 'areqs'}
            fallback={<FilesTab tab={currentTab()} groups={groups()} />}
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
  onOpenConversation: ((id: string) => void) | undefined;
  onOpenSession: ((id: string) => void) | undefined;
}): JSX.Element {
  const inScope = createMemo(() =>
    props.groups.flatMap(g =>
      areqsInScope(g.record, props.allAreqs).map(scoped => ({ group: g, scoped })),
    ),
  );

  return (
    <div class="space-y-4">
      <section data-testid="areqs-needs-approval" aria-label="Needs your approval">
        <h3 class="mb-1 text-xs font-semibold uppercase tracking-wide text-secondary">
          Needs your approval
          <span class="ml-1 text-muted">{props.ledger.needsApproval.length}</span>
        </h3>
        <Show
          when={props.ledger.needsApproval.length > 0}
          fallback={<p class="text-xs text-muted">No AREQ is waiting for your approval.</p>}
        >
          <div class="space-y-2">
            <For each={props.ledger.needsApproval}>
              {areq => (
                <ProposedAreqCard
                  areq={areq}
                  api={props.api}
                  onChanged={props.onChanged}
                  onOpenConversation={props.onOpenConversation}
                />
              )}
            </For>
          </div>
        </Show>
      </section>

      <section data-testid="areqs-in-scope" aria-label="In this scope">
        <h3 class="mb-1 text-xs font-semibold uppercase tracking-wide text-secondary">
          In this scope
          <span class="ml-1 text-muted">{inScope().length}</span>
        </h3>
        <Show
          when={inScope().length > 0}
          fallback={<p class="text-xs text-muted">No AREQ changes in this scope.</p>}
        >
          <ul class="space-y-1">
            <For each={inScope()}>
              {({ group, scoped }) => (
                <li
                  class="rounded border border-bdr-subtle bg-surface-page px-2 py-1"
                  data-testid={`areq-scope-${group.key}-${scoped.id}`}
                >
                  <div class="flex items-center gap-2 text-xs">
                    <span class="rounded bg-surface-hover px-1 uppercase text-[10px] text-muted">
                      {scoped.change}
                    </span>
                    <span class="font-mono text-heading">{scoped.id}</span>
                    <Show when={scoped.areq}>
                      {a => <span class="truncate text-secondary">{a().title}</span>}
                    </Show>
                    <span class="ml-auto truncate text-muted">{group.label}</span>
                  </div>
                  <div class="truncate font-mono text-[11px] text-muted">{scoped.path}</div>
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
                  <div class="space-y-1.5">
                    <For each={g.items}>
                      {areq => (
                        <UndeliveredAreqCard
                          areq={areq}
                          onOpenConversation={props.onOpenConversation}
                          onOpenSession={props.onOpenSession}
                        />
                      )}
                    </For>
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

function ProposedAreqCard(props: {
  areq: Areq;
  api: ChangesApi;
  onChanged: () => Promise<void>;
  onOpenConversation: ((id: string) => void) | undefined;
}): JSX.Element {
  const id = () => props.areq.key;
  const [editing, setEditing] = createSignal(false);
  const [draft, setDraft] = createSignal(props.areq.text);
  const [rejecting, setRejecting] = createSignal(false);
  const [reason, setReason] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [failure, setFailure] = createSignal<string | undefined>();

  /** Runs an action, then re-reads the ledger; true when both succeeded. */
  async function run(action: () => Promise<unknown>): Promise<boolean> {
    setBusy(true);
    setFailure(undefined);
    try {
      await action();
      await props.onChanged();
      return true;
    } catch (e) {
      setFailure(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(false);
    }
  }

  return (
    <article
      class="rounded border border-cyan-500/40 bg-surface-page p-2"
      data-testid={`areq-card-${id()}`}
    >
      <header class="flex items-start gap-2">
        <div class="min-w-0 flex-1">
          <div class="truncate text-xs font-medium text-heading">{props.areq.title}</div>
          <div class="truncate font-mono text-[11px] text-muted">
            {props.areq.repo}
            {props.areq.specPath ? ` · ${props.areq.specPath}` : ''}
          </div>
        </div>
        <Show when={props.areq.conversationId}>
          {conversation => (
            <button
              type="button"
              class="text-[11px] text-brand hover:underline"
              data-testid={`areq-conversation-${id()}`}
              onClick={() => props.onOpenConversation?.(conversation())}
            >
              conversation
            </button>
          )}
        </Show>
      </header>

      <Show
        when={editing()}
        fallback={<p class="mt-1 whitespace-pre-wrap text-xs text-secondary">{props.areq.text}</p>}
      >
        <textarea
          data-testid={`areq-editor-${id()}`}
          class="mt-1 w-full rounded border border-bdr bg-surface-card p-1 text-xs text-heading"
          rows={4}
          value={draft()}
          onInput={e => setDraft(e.currentTarget.value)}
        />
      </Show>

      <Show when={props.areq.origin}>
        <p class="mt-1 text-[11px] italic text-muted">{props.areq.origin}</p>
      </Show>

      <Show when={failure()}>
        {message => <p class="mt-1 text-[11px] text-red-400">{message()}</p>}
      </Show>

      <Show when={rejecting()}>
        <input
          data-testid={`areq-reject-reason-${id()}`}
          class="mt-1 w-full rounded border border-bdr bg-surface-card px-1 py-0.5 text-xs"
          placeholder="Reason (optional)"
          value={reason()}
          onInput={e => setReason(e.currentTarget.value)}
        />
      </Show>

      <footer class="mt-2 flex flex-wrap items-center gap-1.5">
        <Show
          when={!editing()}
          fallback={
            <>
              <button
                type="button"
                class={BTN_PRIMARY}
                disabled={busy()}
                data-testid={`areq-save-${id()}`}
                onClick={() =>
                  void run(() => props.api.rewordAreq(id(), { text: draft() })).then(ok => {
                    if (ok) setEditing(false);
                  })
                }
              >
                Save
              </button>
              <button
                type="button"
                class={BTN}
                data-testid={`areq-cancel-${id()}`}
                onClick={() => {
                  setDraft(props.areq.text);
                  setEditing(false);
                }}
              >
                Cancel
              </button>
            </>
          }
        >
          <Show
            when={!rejecting()}
            fallback={
              <>
                <button
                  type="button"
                  class={BTN}
                  disabled={busy()}
                  data-testid={`areq-reject-confirm-${id()}`}
                  onClick={() =>
                    void run(() => props.api.rejectAreq(id(), reason().trim() || undefined))
                  }
                >
                  Confirm reject
                </button>
                <button type="button" class={BTN} onClick={() => setRejecting(false)}>
                  Cancel
                </button>
              </>
            }
          >
            <button
              type="button"
              class={BTN_PRIMARY}
              disabled={busy()}
              data-testid={`areq-approve-${id()}`}
              onClick={() => void run(() => props.api.approveAreq(id()))}
            >
              Approve
            </button>
            <button
              type="button"
              class={BTN}
              data-testid={`areq-reword-${id()}`}
              onClick={() => {
                setDraft(props.areq.text);
                setEditing(true);
              }}
            >
              Reword
            </button>
            <button
              type="button"
              class={BTN}
              data-testid={`areq-reject-${id()}`}
              onClick={() => setRejecting(true)}
            >
              Reject
            </button>
          </Show>
        </Show>
      </footer>
    </article>
  );
}

function UndeliveredAreqCard(props: {
  areq: Areq;
  onOpenConversation: ((id: string) => void) | undefined;
  onOpenSession: ((id: string) => void) | undefined;
}): JSX.Element {
  const a = () => props.areq;
  return (
    <article
      class="rounded border border-bdr-subtle bg-surface-page p-2"
      data-testid={`areq-card-${a().key}`}
    >
      <header class="flex items-center gap-2 text-xs">
        <span class="font-mono text-heading">{a().id ?? 'new'}</span>
        <span class="truncate text-secondary">{a().title}</span>
        <Show when={a().stuck}>
          <span
            class="ml-auto rounded bg-red-500/15 px-1 text-[10px] uppercase text-red-400"
            data-testid={`areq-stuck-${a().key}`}
          >
            stuck
          </span>
        </Show>
      </header>
      <dl class="mt-1 grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-[11px] text-muted">
        <dt>Stage</dt>
        <dd>
          {stageLabel(a().stage)} · {ageInStage(a().stageSince, Date.now())}
        </dd>
        <Show when={a().initiative}>
          <dt>Initiative</dt>
          <dd>{a().initiative}</dd>
        </Show>
        <Show when={a().milestones.length > 0}>
          <dt>Milestones</dt>
          <dd class="font-mono">
            {a()
              .milestones.map(m => `${m.file.split('/').pop()} (${m.id})`)
              .join(', ')}
          </dd>
        </Show>
        <Show when={a().sessions.length > 0}>
          <dt>Sessions</dt>
          <dd>
            <For each={a().sessions}>
              {(s, i) => (
                <>
                  {i() > 0 ? ', ' : ''}
                  <button
                    type="button"
                    class="hover:text-brand"
                    onClick={() => props.onOpenSession?.(s)}
                  >
                    {s}
                  </button>
                </>
              )}
            </For>
          </dd>
        </Show>
      </dl>
    </article>
  );
}

function FilesTab(props: { tab: SidebarTabId; groups: readonly ScopeGroup[] }): JSX.Element {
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
          {g => (
            <section data-testid={`scope-group-${g.key}`} class="rounded border border-bdr-subtle">
              <header class="flex items-center gap-2 border-b border-bdr-subtle bg-surface-hover px-2 py-1">
                <span class="truncate text-xs font-medium text-heading">{g.label}</span>
                <span class="truncate text-[11px] text-muted">{g.subtitle}</span>
                <Show when={g.stageLabel}>
                  <span class="ml-auto rounded bg-surface-page px-1 text-[10px] text-secondary">
                    {g.stageLabel}
                  </span>
                </Show>
              </header>
              <Show when={wide(g.record).length > 0}>
                <div class="border-b border-bdr-subtle bg-amber-500/5 px-2 py-1">
                  <div class="text-[10px] font-semibold uppercase text-amber-400">
                    Wide blast radius
                  </div>
                  <For each={wide(g.record)}>{f => <FileRow file={f} showPatch={false} />}</For>
                </div>
              </Show>
              <For each={filesForTab(g.record, props.tab)}>
                {f => <FileRow file={f} showPatch={props.tab === 'code'} />}
              </For>
            </section>
          )}
        </For>
      </div>
    </Show>
  );
}

function FileRow(props: { file: FileChange; showPatch: boolean }): JSX.Element {
  return (
    <div class="px-2 py-1">
      <div class="flex items-center gap-2 text-xs">
        <span class="w-14 flex-shrink-0 text-[10px] uppercase text-muted">{props.file.status}</span>
        <span class="truncate font-mono text-secondary">{props.file.path}</span>
      </div>
      <Show when={props.showPatch && props.file.patch}>
        {patch => (
          <pre class="mt-1 overflow-x-auto rounded bg-surface-page p-1 font-mono text-[11px] leading-snug text-secondary">
            {patch()}
          </pre>
        )}
      </Show>
    </div>
  );
}

export type { BranchChanges };
export default ChangesSidebar;
