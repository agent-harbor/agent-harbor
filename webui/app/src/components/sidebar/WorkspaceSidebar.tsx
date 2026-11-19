/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The left sidebar (specs/WebUI-PRD.md, WHOME-AREQ2/3), the same on the home
 * page and the task page: New Conversation and the history search, then Manager
 * conversations, Active branches (every live session under its workspace
 * branch, with the branch's plans and their campaigns) and History. Every row has
 * the task list's spacing and size (`TaskListItem`: `px-3 py-2 rounded-lg`,
 * `text-xs`, session prompts in `font-mono`). A progress pie is a button that
 * opens the progress popup; a row with more than one active session under it
 * ends with a count pill that shows those sessions as an indented tree.
 *
 * Widening it (dragging its handle, or maximizing it with a double click on the
 * top bar's sidebar toggle, which widens it in place and never changes the URL) reflows it progressively, the operator's
 * design of 2026-11-18: from about 640 px (600) the rows become the dashboard's
 * own cards (`LiveSessionCard`, the dashboard `SessionCard`'s body, for
 * sessions; the same card frame for conversations, branches and history
 * entries) in two columns, three from about 960 px (900) and four from about
 * 1280 px (1200): container queries on the sidebar, which is a CSS container.
 * The breakpoints sit a little below the round widths so that a 640 px column
 * (its border included) already shows two. Renders only from its ViewModel.
 */

import { For, Match, Show, Switch, onCleanup, onMount, type JSX } from 'solid-js';

import { SessionCardServicesProvider } from '../../contexts/SessionCardServicesContext';
import { StepUpPrompt } from '../data-access/StepUpPrompt';
import { LiveSessionCard } from '../task-feed/session/LiveSessionCard';
import { SESSION_CARD_FRAME, SESSION_CARD_SURFACE } from '../task-feed/session/SessionCardView';
import { HistorySearch } from '../task-details/HistorySearch';
import { ProgressDot, progressDotTone, type ProgressDotTone } from '../task-details/ProgressDot';
import { TaskProgressViewer } from '../task-details/TaskProgressViewer';
import { SIGN_IN_COMMAND } from '../../lib/chat-history-access';
import { formatLastActivity } from '../../lib/chat-history-time';
import { Present } from '../../lib/Present';
import type {
  CampaignNode,
  ConversationNode,
  InitiativeNode,
  SessionNode,
} from '../../pages/home/home-tree';
import type { ChatHistorySessionItemDto } from '../../pages/task-details/history-types';
import type { WorkspaceSidebarVM } from './workspace-sidebar-vm';
import { activeSessions, forestHas, initiativeSessions, sessionsProgress } from './workspace-tree';

/** The colour a campaign's or an initiative's state gives its pie. */
const STATE_TONE: Record<string, ProgressDotTone> = {
  running: 'running',
  waiting: 'waiting',
  failed: 'failed',
  stalled: 'failed',
  completed: 'done',
  planned: 'idle',
};

const stateTone = (state: string): ProgressDotTone => STATE_TONE[state] ?? 'idle';

const fraction = (completed: number, total: number) => (total > 0 ? completed / total : 0);

/** One indentation step of a nested session. */
const INDENT_PX = 14;

/**
 * A group's blocks: a list of rows, then (as the sidebar widens) a grid of
 * cards in two, three and four columns. The sidebar is the CSS container.
 */
const GRID =
  'space-y-0.5 px-2 @min-[600px]:grid @min-[600px]:grid-cols-2 @min-[600px]:items-start @min-[600px]:gap-3 @min-[600px]:space-y-0 @min-[600px]:px-3 @min-[900px]:grid-cols-3 @min-[1200px]:grid-cols-4';

/**
 * A card that is not a session's (a conversation, an initiative, a history
 * entry): the dashboard session card's frame around the sidebar's rows.
 */
function CardFrame(props: { kind: string; id: string; children: JSX.Element }): JSX.Element {
  return (
    <div
      class={`${SESSION_CARD_FRAME} ${SESSION_CARD_SURFACE} p-1!`}
      data-testid="sidebar-card"
      data-card={props.kind}
      data-id={props.id}
    >
      {props.children}
    </div>
  );
}

/** A block: its card when the sidebar shows cards, else its rows. */
function Block(props: {
  vm: WorkspaceSidebarVM;
  kind: string;
  id: string;
  children: JSX.Element;
}): JSX.Element {
  return (
    <Show when={props.vm.cards()} fallback={props.children}>
      <CardFrame kind={props.kind} id={props.id}>
        {props.children}
      </CardFrame>
    </Show>
  );
}

/**
 * One row of the sidebar, whatever it shows. Its title is a button stretched
 * over the row (its `::after` covers it), so a click anywhere opens it; the
 * pie and the count pill sit above it as buttons of their own.
 */
function Row(props: {
  node: 'conversation' | 'initiative' | 'campaign' | 'session' | 'history';
  id: string;
  title: string;
  depth?: number;
  selected?: boolean;
  /** A collapsed row whose hidden sessions hold the selection. */
  holdsSelection?: boolean;
  mono?: boolean;
  bold?: boolean;
  class?: string;
  leading: JSX.Element;
  trailing?: JSX.Element;
  /** A second, muted line (a session's handle, WSID-AREQ1). */
  second?: JSX.Element;
  onOpen: () => void;
  attrs?: Record<string, string | undefined>;
}): JSX.Element {
  return (
    <div
      class={`relative w-full min-w-0 rounded-lg border px-3 py-2 transition-colors duration-150 ${
        props.selected
          ? 'border-brand/30 bg-surface-hover'
          : props.holdsSelection
            ? 'border-brand/15 hover:bg-surface-hover/50'
            : 'border-transparent hover:bg-surface-hover/50'
      } ${props.class ?? ''}`}
      style={props.depth ? { 'padding-left': `calc(0.75rem + ${props.depth * INDENT_PX}px)` } : {}}
      data-node={props.node}
      data-id={props.id}
      data-selected={props.selected ? '' : undefined}
      data-holds-selection={props.holdsSelection ? '' : undefined}
      data-testid={`sidebar-row-${props.id}`}
      {...props.attrs}
    >
      <div class="flex min-w-0 items-center gap-2">
        {props.leading}
        <button
          type="button"
          class={`min-w-0 flex-1 cursor-pointer truncate text-left text-xs after:absolute after:inset-0 after:rounded-lg focus-visible:outline-none focus-visible:after:ring-1 focus-visible:after:ring-brand/50 ${
            props.mono ? 'font-mono' : ''
          } ${props.bold ? 'font-semibold' : ''} ${props.selected ? 'text-primary' : 'text-secondary'}`}
          title={props.title}
          aria-current={props.selected ? 'page' : undefined}
          data-row-title
          onClick={() => props.onOpen()}
        >
          {props.title}
        </button>
        {props.trailing}
      </div>
      {props.second}
    </div>
  );
}

/** The progress pie of a row: a button that opens the progress popup. */
function ProgressPie(props: {
  tone: ProgressDotTone;
  completed: number;
  total: number;
  label: string;
  testId: string;
  onOpen: () => void;
}): JSX.Element {
  const name = () => `${props.completed} of ${props.total} milestones`;
  return (
    <button
      type="button"
      class="relative z-10 -m-1 flex flex-none cursor-pointer items-center justify-center rounded p-1 hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-brand/50"
      aria-label={name()}
      title={`${props.label} · ${name()}: show the milestones`}
      onClick={event => {
        event.stopPropagation();
        props.onOpen();
      }}
    >
      <ProgressDot
        tone={props.tone}
        fraction={fraction(props.completed, props.total)}
        title={name()}
        testId={props.testId}
      />
    </button>
  );
}

/** The count of active sessions under a row, which shows or hides them. */
function ActiveCount(props: { count: number; open: boolean; onToggle: () => void }) {
  return (
    <button
      type="button"
      class={`relative z-10 flex h-4 min-w-4 flex-none cursor-pointer items-center justify-center rounded-full border px-1 font-mono text-[10px] leading-none transition-colors focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-brand/50 ${
        props.open
          ? 'border-brand/40 bg-brand/15 text-brand'
          : 'border-bdr-subtle bg-surface-hover text-secondary hover:text-heading'
      }`}
      aria-expanded={props.open}
      aria-label={`${props.count} active sessions`}
      title={props.open ? 'Hide the nested sessions' : 'Show the nested sessions'}
      data-testid="sidebar-active-count"
      onClick={event => {
        event.stopPropagation();
        props.onToggle();
      }}
    >
      {props.count}
    </button>
  );
}

function Badge(props: { count: number; label: string }) {
  return (
    <Show when={props.count > 0}>
      <span
        class="flex-none rounded-full bg-amber-500/20 px-1.5 text-[10px] font-bold text-amber-300"
        title={props.label}
        aria-label={props.label}
        data-testid="tree-badge"
      >
        {props.count}
      </span>
    </Show>
  );
}

function AgentTag(props: { agent: string | undefined }) {
  return (
    <Show when={props.agent}>
      <span class="flex-none rounded border border-bdr-subtle bg-surface-hover px-1.5 py-0.5 text-[9px] font-medium tracking-wide text-muted uppercase">
        {props.agent}
      </span>
    </Show>
  );
}

/** Placeholder rows while the tree's reads are pending. */
function LoadingRows() {
  return (
    <div class="space-y-2 px-3 py-1" data-testid="home-tree-loading" aria-label="Loading">
      <div class="h-3 w-3/4 animate-pulse rounded bg-surface-hover" />
      <div class="h-3 w-1/2 animate-pulse rounded bg-surface-hover" />
      <div class="h-3 w-2/3 animate-pulse rounded bg-surface-hover" />
    </div>
  );
}

function GroupHeading(props: { title: string }) {
  return (
    <h3 class="px-4 pt-4 pb-1 text-[10px] font-bold tracking-wider text-muted uppercase">
      {props.title}
    </h3>
  );
}

/**
 * The sessions nested under a row: the whole indented tree once its count pill
 * is pressed; the one active session alone when only one is active; else none.
 */
function Nested(props: {
  expandKey: string;
  sessions: SessionNode[];
  depth: number;
  vm: WorkspaceSidebarVM;
}): JSX.Element {
  const active = () => activeSessions(props.sessions);
  return (
    <Switch>
      <Match when={active().length > 1 && props.vm.isExpanded(props.expandKey)}>
        <For each={props.sessions}>
          {node => <SessionRow node={node} depth={props.depth} vm={props.vm} inTree />}
        </For>
      </Match>
      <Match when={active().length === 1 && active()[0]}>
        {node => <SessionRow node={node()} depth={props.depth} vm={props.vm} />}
      </Match>
    </Switch>
  );
}

/**
 * Whether a row's nested sessions hold the selection where the sidebar does
 * not show it (collapsed, or below the one active session shown).
 */
function holdsHidden(vm: WorkspaceSidebarVM, key: string, sessions: SessionNode[]): boolean {
  const selected = vm.selectedSessionId();
  if (!forestHas(sessions, selected)) return false;
  const active = activeSessions(sessions);
  if (active.length > 1) return !vm.isExpanded(key);
  return !(active.length === 1 && forestHas([active[0]!], selected));
}

/**
 * A session row. Inside a tree a count pill opened (`inTree`) every descendant
 * shows, indented; elsewhere the row has its own pill.
 */
function SessionRow(props: {
  node: SessionNode;
  depth: number;
  vm: WorkspaceSidebarVM;
  inTree?: boolean;
}): JSX.Element {
  const vm = props.vm;
  const active = () => activeSessions(props.node.children);
  const label = () => (props.node.kind === 'observed' ? 'Observed sub-agent' : props.node.status);
  return (
    <>
      <Row
        node="session"
        id={props.node.id}
        title={props.node.title}
        depth={props.depth}
        mono
        selected={props.node.id === vm.selectedSessionId()}
        holdsSelection={!props.inTree && holdsHidden(vm, props.node.id, props.node.children)}
        class={props.node.kind === 'observed' ? 'italic' : ''}
        attrs={{ 'data-kind': props.node.kind ?? 'session', 'data-status': props.node.status }}
        leading={
          <Show
            when={props.node.progress && props.node.progress.total > 0 && props.node.progress}
            fallback={
              <ProgressDot
                tone={progressDotTone(props.node.status)}
                pulse={progressDotTone(props.node.status) === 'running'}
                title={label()}
              />
            }
          >
            {progress => (
              <ProgressPie
                tone={progressDotTone(props.node.status)}
                completed={progress().completed}
                total={progress().total}
                label={props.node.title}
                testId="session-progress-dot"
                onOpen={() => vm.openProgress({ kind: 'session', session: props.node })}
              />
            )}
          </Show>
        }
        trailing={
          <>
            <Show when={props.node.kind === 'fork'}>
              <span class="flex-none text-[9px] text-muted uppercase">fork</span>
            </Show>
            <AgentTag agent={props.node.agent} />
            <Badge count={props.node.inbox} label="Waiting on you" />
            <Show when={!props.inTree && active().length > 1}>
              <ActiveCount
                count={active().length}
                open={vm.isExpanded(props.node.id)}
                onToggle={() => vm.toggleExpanded(props.node.id)}
              />
            </Show>
          </>
        }
        second={
          <Show when={props.node.handle}>
            {handle => (
              <div
                class={`mt-0.5 ml-4 truncate font-mono text-[10px] text-muted ${
                  handle().superseded ? 'line-through opacity-70' : ''
                }`}
                title={
                  handle().superseded
                    ? `${handle().text} (this session no longer holds the handle)`
                    : handle().text
                }
                data-testid={`sidebar-handle-${props.node.id}`}
              >
                {handle().text}
              </div>
            )}
          </Show>
        }
        onOpen={() => vm.openSession(props.node.id)}
      />
      <Show
        when={props.inTree}
        fallback={
          <Nested
            expandKey={props.node.id}
            sessions={props.node.children}
            depth={props.depth + 1}
            vm={vm}
          />
        }
      >
        <For each={props.node.children}>
          {child => <SessionRow node={child} depth={props.depth + 1} vm={vm} inTree />}
        </For>
      </Show>
    </>
  );
}

/**
 * A top-level session as the dashboard's session card (the sidebar shows
 * cards), with the sessions nested under it as rows below it.
 */
function SessionCardBlock(props: { node: SessionNode; vm: WorkspaceSidebarVM }): JSX.Element {
  const vm = props.vm;
  // The card's title is a link to the session (the dashboard's); here it opens
  // the session as the sidebar does, keeping the history search. A modified
  // click (a new tab) is the link's own.
  const linkClick = (event: MouseEvent) => {
    const link = (event.target as Element | null)?.closest?.('a[href]');
    if (!link || event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
    event.preventDefault();
    event.stopPropagation();
    vm.openSession(props.node.id);
  };
  const active = () => activeSessions(props.node.children);
  return (
    <div
      class="min-w-0"
      data-testid="sidebar-card"
      data-card="session"
      data-id={props.node.id}
      ref={element => element.addEventListener('click', linkClick, true)}
    >
      <LiveSessionCard
        session={vm.cardRecord(props.node)}
        isSelected={props.node.id === vm.selectedSessionId()}
        onSelect={() => vm.openSession(props.node.id)}
        onStop={() => vm.stopSession(props.node.id)}
        onCancel={() => vm.cancelSession(props.node.id)}
        notify={(kind, text) => vm.notify(kind, text)}
      />
      <Show when={active().length > 1}>
        <div class="mt-1 flex items-center gap-2 px-3 text-[10px] text-muted">
          <ActiveCount
            count={active().length}
            open={vm.isExpanded(props.node.id)}
            onToggle={() => vm.toggleExpanded(props.node.id)}
          />
          active sub-sessions
        </div>
      </Show>
      <Nested expandKey={props.node.id} sessions={props.node.children} depth={1} vm={vm} />
    </div>
  );
}

/** A top-level session: its card when the sidebar shows cards, else its row. */
function TopSession(props: { node: SessionNode; vm: WorkspaceSidebarVM }): JSX.Element {
  return (
    <Show
      when={props.vm.cards()}
      fallback={<SessionRow node={props.node} depth={0} vm={props.vm} />}
    >
      <SessionCardBlock node={props.node} vm={props.vm} />
    </Show>
  );
}

function ConversationRow(props: { node: ConversationNode; vm: WorkspaceSidebarVM }) {
  return (
    <Row
      node="conversation"
      id={props.node.id}
      title={props.node.title}
      selected={props.node.id === props.vm.selectedConversationId()}
      bold={props.node.unread}
      class={props.node.state === 'settled' ? 'opacity-50' : ''}
      attrs={{ 'data-state': props.node.state }}
      leading={
        <span
          class={`h-2.5 w-2.5 flex-none rounded-full ${props.node.unread ? 'bg-brand' : 'border border-bdr'}`}
          role="img"
          aria-label={props.node.unread ? 'Unread' : 'Read'}
          title={props.node.unread ? 'Unread' : 'Read'}
        />
      }
      trailing={
        <>
          <Show when={props.node.origin !== 'operator'}>
            <span class="flex-none text-[9px] text-muted uppercase">{props.node.origin}</span>
          </Show>
          <Badge count={props.node.badge} label={`${props.node.badge} waiting on you`} />
        </>
      }
      onOpen={() => props.vm.openConversation(props.node.id)}
    />
  );
}

function CampaignRow(props: {
  initiative: InitiativeNode;
  campaign: CampaignNode;
  vm: WorkspaceSidebarVM;
}) {
  const vm = props.vm;
  const key = () => `${props.initiative.id}/${props.campaign.id}`;
  const active = () => activeSessions(props.campaign.sessions);
  return (
    <>
      <Row
        node="campaign"
        id={props.campaign.id}
        title={`${props.campaign.title}${
          props.campaign.currentMilestone ? ` — ${props.campaign.currentMilestone}` : ''
        }`}
        depth={1}
        holdsSelection={holdsHidden(vm, key(), props.campaign.sessions)}
        attrs={{ 'data-state': props.campaign.state }}
        leading={
          <ProgressPie
            tone={stateTone(props.campaign.state)}
            completed={props.campaign.completed}
            total={props.campaign.total}
            label={`${props.campaign.title} (${props.campaign.state})`}
            testId="campaign-progress-dot"
            onOpen={() => vm.openProgress({ kind: 'campaign', campaign: props.campaign })}
          />
        }
        trailing={
          <>
            <span class="flex-none font-mono text-[10px] text-muted">
              {props.campaign.completed}/{props.campaign.total}
            </span>
            <Show when={active().length > 1}>
              <ActiveCount
                count={active().length}
                open={vm.isExpanded(key())}
                onToggle={() => vm.toggleExpanded(key())}
              />
            </Show>
          </>
        }
        onOpen={() => vm.openProgress({ kind: 'campaign', campaign: props.campaign })}
      />
      <Nested expandKey={key()} sessions={props.campaign.sessions} depth={2} vm={vm} />
    </>
  );
}

/**
 * One row of Active branches (`InitiativeNode`): a branch with its plans (the
 * branch name, then the plans' title as a muted second line, the operator,
 * 2026-11-19: "let the top level item be an actual branch name"; a pie per
 * campaign),
 * a branch with sessions and no plan (titled by its name, a pie only when a
 * session reports progress), or the sessions of a working directory with no
 * known branch. Its live sessions no campaign names nest under it, with the
 * count pill, as a campaign's do.
 */
function InitiativeBlock(props: { node: InitiativeNode; vm: WorkspaceSidebarVM }) {
  const vm = props.vm;
  const kind = () => props.node.kind ?? 'plan';
  const sessions = () => props.node.sessions ?? [];
  const sessionsKey = () => `${props.node.id}/sessions`;
  // A lone session shows itself (with its own pill for its sub-sessions);
  // several are counted by the row's pill.
  const lone = () => (sessions().length === 1 ? sessions()[0] : undefined);
  const active = () => (lone() ? [] : activeSessions(sessions()));
  const hasPlan = () => props.node.campaigns.length > 0;
  // The branch, repo-qualified when ambiguous; a plan whose campaigns name no
  // one branch keeps its title.
  const branch = () => props.node.branchLabel ?? props.node.branch;
  const primary = () => (kind() === 'plan' ? (branch() ?? props.node.title) : props.node.title);
  const planTitle = () => (kind() === 'plan' && branch() ? props.node.title : undefined);
  const completed = () => props.node.campaigns.reduce((n, c) => n + c.completed, 0);
  const total = () => props.node.campaigns.reduce((n, c) => n + c.total, 0);
  // A plan-less branch draws a pie only when a session under it reports progress.
  const sessionProgress = () => (hasPlan() ? null : sessionsProgress(sessions()));
  // Waiting while a session under it waits on the operator, else its own state.
  const state = () => (props.node.inbox > 0 ? 'waiting' : props.node.state);
  const holds = () =>
    forestHas(initiativeSessions(props.node), vm.selectedSessionId()) &&
    (hasPlan() || (!lone() && holdsHidden(vm, sessionsKey(), sessions())));
  const pie = (p: { completed: number; total: number }) => (
    <ProgressPie
      tone={stateTone(state())}
      completed={p.completed}
      total={p.total}
      label={`${props.node.title} (${state()})`}
      testId="initiative-progress-dot"
      onOpen={() => vm.openProgress({ kind: 'initiative', initiative: props.node })}
    />
  );
  return (
    <>
      <div
        class={vm.cards() ? `${SESSION_CARD_FRAME} ${SESSION_CARD_SURFACE} p-1!` : ''}
        data-block="initiative"
        data-kind={kind()}
        data-id={props.node.id}
        data-testid={vm.cards() ? 'sidebar-card' : undefined}
        data-card={vm.cards() ? 'initiative' : undefined}
      >
        <Row
          node="initiative"
          id={props.node.id}
          title={primary()}
          bold={kind() !== 'workdir'}
          mono={kind() === 'branch' || planTitle() !== undefined}
          class={kind() === 'workdir' ? '[&_[data-row-title]]:text-muted' : ''}
          holdsSelection={holds()}
          attrs={{ 'data-state': props.node.state, 'data-kind': kind() }}
          leading={
            <Show
              when={hasPlan()}
              fallback={
                <Show
                  when={sessionProgress()}
                  fallback={
                    <span
                      class="h-2.5 w-2.5 flex-none rounded-full border border-bdr"
                      aria-hidden="true"
                    />
                  }
                >
                  {p => pie(p())}
                </Show>
              }
            >
              {pie({ completed: completed(), total: total() })}
            </Show>
          }
          trailing={
            <>
              <Show when={props.node.undeliveredAreqs > 0}>
                <span
                  class="flex-none text-[9px] text-muted"
                  title="Approved AREQs of this branch's plans not shipped yet"
                  data-testid="initiative-undelivered"
                >
                  {props.node.undeliveredAreqs} undelivered
                </span>
              </Show>
              <Show when={hasPlan()}>
                <span class="flex-none font-mono text-[10px] text-muted">
                  {completed()}/{total()}
                </span>
              </Show>
              <Badge count={props.node.inbox} label="Sessions waiting on you" />
              <Show when={active().length > 1}>
                <ActiveCount
                  count={active().length}
                  open={vm.isExpanded(sessionsKey())}
                  onToggle={() => vm.toggleExpanded(sessionsKey())}
                />
              </Show>
            </>
          }
          second={
            <Show when={planTitle()}>
              {title => (
                <div
                  class="truncate pl-[1.125rem] text-[10px] text-muted"
                  title={`Plan: ${title()}`}
                  data-testid="initiative-plan-title"
                >
                  {title()}
                </div>
              )}
            </Show>
          }
          onOpen={() => vm.openProgress({ kind: 'initiative', initiative: props.node })}
        />
        <For each={props.node.campaigns}>
          {campaign => <CampaignRow initiative={props.node} campaign={campaign} vm={vm} />}
        </For>
        <Show when={!vm.cards()}>
          <Show
            when={lone()}
            fallback={<Nested expandKey={sessionsKey()} sessions={sessions()} depth={1} vm={vm} />}
          >
            {node => <SessionRow node={node()} depth={1} vm={vm} />}
          </Show>
        </Show>
      </div>
      {/* Widened, the branch's sessions are the dashboard's cards beside it. */}
      <Show when={vm.cards()}>
        <For each={sessions()}>{node => <SessionCardBlock node={node} vm={vm} />}</For>
      </Show>
    </>
  );
}

/** A row's clickable tag: above the row's stretched title button. */
const TAG_BUTTON =
  'relative z-10 cursor-pointer rounded hover:text-brand focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-brand/50';

/** A history entry the tree does not hold: a chat, or a coding session the history index found. */
function HistoryEntryRow(props: { item: ChatHistorySessionItemDto; vm: WorkspaceSidebarVM }) {
  const chat = () => props.item.sessionKind === 'chat';
  // The label shows the account email, else the browser profile, so the filter follows suit.
  const account = () => props.item.accountEmail || props.item.profileName || null;
  const addAccountFilter = () => {
    if (props.item.accountEmail) props.vm.addFilter('account', props.item.accountEmail);
    else if (props.item.profileName) props.vm.addFilter('profile', props.item.profileName);
  };
  return (
    <Row
      node="history"
      id={props.item.id}
      title={props.item.title || props.item.id}
      mono
      selected={props.item.id === props.vm.selectedSessionId()}
      attrs={{ 'data-session-kind': props.item.sessionKind }}
      leading={
        <Show when={chat()} fallback={<ProgressDot tone="done" title="Finished session" />}>
          <span
            class="h-2.5 w-2.5 flex-none rounded-full bg-brand/70"
            role="img"
            aria-label="Chat session"
            title="Chat session"
          />
        </Show>
      }
      trailing={
        <>
          <Show when={props.item.provider}>
            {provider => (
              <button
                type="button"
                class={`flex-none border border-bdr-subtle bg-surface-hover px-1.5 py-0.5 text-[9px] font-medium tracking-wide text-muted uppercase ${TAG_BUTTON}`}
                title={`Filter by provider:${provider().toLowerCase()}`}
                data-testid={`chat-history-sidebar-provider-${props.item.id}`}
                onClick={event => {
                  event.stopPropagation();
                  props.vm.addFilter('provider', provider());
                }}
              >
                {provider()}
              </button>
            )}
          </Show>
          <Present when={formatLastActivity(props.item.updatedAt)}>
            {label => (
              <time
                class="flex-none font-mono text-[10px] text-muted"
                dateTime={props.item.updatedAt}
                title={`Last activity ${new Date(props.item.updatedAt).toLocaleString()}`}
              >
                {label()}
              </time>
            )}
          </Present>
        </>
      }
      second={
        <>
          <Show when={account()}>
            {label => (
              <div class="mt-0.5 ml-4 flex min-w-0">
                <button
                  type="button"
                  class={`truncate text-left font-mono text-[10px] text-muted ${TAG_BUTTON}`}
                  title={
                    props.item.accountEmail
                      ? `Filter by account:${props.item.accountEmail}`
                      : `Filter by profile:${props.item.profileName ?? ''}`
                  }
                  data-testid={`chat-history-sidebar-account-${props.item.id}`}
                  onClick={event => {
                    event.stopPropagation();
                    addAccountFilter();
                  }}
                >
                  {label()}
                </button>
              </div>
            )}
          </Show>
          {/* A keyword search's match, as the server quotes it. */}
          <Show when={props.item.snippet}>
            <div class="mt-0.5 ml-4 line-clamp-2 text-[10px] text-muted">{props.item.snippet}</div>
          </Show>
        </>
      }
      onOpen={() => props.vm.openSession(props.item.id)}
    />
  );
}

/** Why the history list is out of date or cannot be read (TDP-AREQ12, SDS5, SDS6). */
function HistoryNotices(props: { vm: WorkspaceSidebarVM }) {
  const vm = props.vm;
  const stepUp = () => {
    const notice = vm.historyNotice();
    return notice?.kind === 'step-up' ? notice.requirement : undefined;
  };
  const stale = () => {
    const notice = vm.historyNotice();
    return notice?.kind === 'stale' ? notice.message : undefined;
  };
  return (
    <div class="space-y-1 px-2 pb-1 empty:hidden">
      <Present when={stepUp()}>
        {requirement => (
          <StepUpPrompt
            requirement={requirement()}
            onGranted={() => vm.retryHistory()}
            onDismiss={() => vm.dismissStepUp()}
          />
        )}
      </Present>
      <Show when={vm.historyNotice()?.kind === 'sign-in'}>
        <div
          role="status"
          data-testid="history-sign-in-required"
          class="rounded-lg border border-bdr bg-surface-card px-3 py-2 text-xs text-secondary"
        >
          <p class="font-medium text-primary">Sign in to see your history</p>
          <p class="mt-1">
            This window is not signed in to the Agent Harbor daemon, so it cannot show past sessions
            and chats. Run <code class="font-mono">{SIGN_IN_COMMAND}</code> in a terminal to open a
            signed-in window.
          </p>
        </div>
      </Show>
      <Present when={stale()}>
        {text => (
          <div
            role="status"
            data-testid="sessions-list-stale"
            class="flex items-center justify-between gap-2 rounded-lg border border-bdr bg-surface-card px-3 py-2 text-xs text-secondary"
          >
            <span>{text()}</span>
            <button
              type="button"
              data-testid="sessions-list-retry"
              class="rounded px-2 py-1 font-medium text-brand hover:bg-surface-hover"
              onClick={() => vm.retryHistory()}
            >
              Retry
            </button>
          </div>
        )}
      </Present>
    </div>
  );
}

export function WorkspaceSidebar(props: { vm: WorkspaceSidebarVM }): JSX.Element {
  // Read once: a story passes `vm={create…()}` inline, and every read of the
  // prop would build another ViewModel.
  const vm = props.vm;
  const conversationCount = () =>
    vm.tree().conversations.active.length + vm.tree().conversations.settled.length;
  const shownInitiatives = () =>
    vm.allInitiatives()
      ? vm.tree().initiatives
      : vm.tree().initiatives.slice(0, vm.initiativesShown);
  // The sidebar's width decides between rows and cards (the grid's columns
  // follow its container queries).
  let nav: HTMLElement | undefined;
  onMount(() => {
    if (!nav) return;
    vm.setWidth(nav.clientWidth);
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => {
      if (nav) vm.setWidth(nav.clientWidth);
    });
    observer.observe(nav);
    onCleanup(() => observer.disconnect());
  });
  return (
    <SessionCardServicesProvider services={vm.cardServices}>
      <nav
        ref={nav}
        aria-label="Conversations, active branches and history"
        class="flex h-full min-h-0 flex-col"
        data-testid="left-sidebar"
        data-cards={vm.cards() ? '' : undefined}
      >
        <div class="space-y-2 border-b border-bdr-subtle p-2">
          <button
            type="button"
            onClick={() => vm.newConversation()}
            aria-current={vm.newSelected() ? 'page' : undefined}
            data-testid="sidebar-new-conversation"
            class={`flex w-full items-center justify-center gap-2 rounded-lg border px-3 py-2 text-xs font-medium transition-colors hover:border-brand/30 hover:bg-brand/10 hover:text-brand ${
              vm.newSelected()
                ? 'border-brand/30 bg-brand/10 text-brand'
                : 'border-brand/15 bg-transparent text-brand/60'
            }`}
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
                d="M12 4v16m8-8H4"
              />
            </svg>
            New Conversation
          </button>
          <HistorySearch
            value={vm.query()}
            onChange={value => vm.setQuery(value)}
            facets={vm.facets()}
            placeholder="Search history…"
          />
        </div>

        <div class="flex-1 overflow-y-auto pb-4">
          <Present when={vm.notice()}>
            {notice => (
              <div
                class={`mx-2 mt-2 flex items-center justify-between gap-2 rounded-lg border px-3 py-2 text-[11px] ${
                  notice().kind === 'error'
                    ? 'border-red-500/30 bg-red-500/10 text-red-300'
                    : 'border-emerald-500/30 bg-emerald-500/10 text-emerald-300'
                }`}
                role="status"
                data-testid="sidebar-notice"
              >
                <span>{notice().message}</span>
                <button
                  type="button"
                  class="rounded px-1 hover:bg-surface-hover"
                  aria-label="Dismiss"
                  onClick={() => vm.dismissNotice()}
                >
                  ×
                </button>
              </div>
            )}
          </Present>
          <Show when={vm.error()}>
            <p
              class="mx-2 mt-2 rounded-lg border border-red-500/30 bg-red-500/10 px-3 py-2 text-[11px] text-red-300"
              role="alert"
              data-testid="sidebar-error"
            >
              {vm.error()}
            </p>
          </Show>

          <section data-group="conversations">
            <GroupHeading title="Conversations" />
            <Show when={!vm.loaded()}>
              <LoadingRows />
            </Show>
            <Show when={vm.loaded() && conversationCount() === 0}>
              <p class="px-4 text-[11px] text-muted">No conversations yet.</p>
            </Show>
            <div class={GRID}>
              <For each={[...vm.tree().conversations.active, ...vm.tree().conversations.settled]}>
                {c => (
                  <Block vm={vm} kind="conversation" id={c.id}>
                    <ConversationRow node={c} vm={vm} />
                  </Block>
                )}
              </For>
            </div>
          </section>

          <section data-group="initiatives">
            <GroupHeading title="Active branches" />
            <Show
              when={vm.tree().initiatives.length > 0}
              fallback={
                <Show
                  when={!vm.loaded()}
                  fallback={<p class="px-4 text-[11px] text-muted">No active branches.</p>}
                >
                  <LoadingRows />
                </Show>
              }
            >
              <div class={GRID}>
                <For each={shownInitiatives()}>{i => <InitiativeBlock node={i} vm={vm} />}</For>
              </div>
              <Show when={vm.tree().initiatives.length > vm.initiativesShown}>
                <button
                  type="button"
                  class="mx-4 mt-1 text-[11px] text-brand hover:underline"
                  data-testid="home-tree-initiatives-all"
                  onClick={() => vm.toggleAllInitiatives()}
                >
                  {vm.allInitiatives()
                    ? 'Show fewer'
                    : `Show all ${vm.tree().initiatives.length} active branches`}
                </button>
              </Show>
            </Show>
          </section>

          <section data-group="history">
            <button
              type="button"
              class="flex w-full items-center gap-1 px-4 pt-4 pb-1 text-left"
              aria-expanded={vm.historyOpen()}
              data-testid="sidebar-history-toggle"
              onClick={() => vm.toggleHistory()}
            >
              <span
                class={`text-[9px] text-muted transition-transform ${vm.historyOpen() ? 'rotate-90' : ''}`}
                aria-hidden="true"
              >
                ▶
              </span>
              <span class="text-[10px] font-bold tracking-wider text-muted uppercase">
                History ({vm.historyRows().length})
              </span>
            </button>
            <Show when={vm.historyOpen()}>
              <HistoryNotices vm={vm} />
              <div class={GRID}>
                <For each={vm.historyRows()}>
                  {row => (
                    <Switch>
                      <Match when={row.kind === 'session' ? row.node : undefined}>
                        {node => <TopSession node={node()} vm={vm} />}
                      </Match>
                      <Match when={row.kind === 'entry' ? row.item : undefined}>
                        {item => (
                          <Block vm={vm} kind="history" id={item().id}>
                            <HistoryEntryRow item={item()} vm={vm} />
                          </Block>
                        )}
                      </Match>
                    </Switch>
                  )}
                </For>
              </div>
              <Show when={vm.historyRows().length === 0}>
                <p class="px-4 text-[11px] text-muted" data-testid="sidebar-history-empty">
                  {vm.query() ? 'No session matches the search.' : 'No finished sessions.'}
                </p>
              </Show>
            </Show>
          </section>

          <Show when={vm.mocked().length > 0}>
            <p class="px-4 pt-4 text-[10px] text-amber-300/80" data-testid="sidebar-mocked">
              Fixture data (the server has no route yet): {vm.mocked().join(', ')}
            </p>
          </Show>
        </div>

        <TaskProgressViewer
          isOpen={vm.progress() !== null}
          onClose={() => vm.closeProgress()}
          taskName={vm.progress()?.title ?? ''}
          milestones={vm.progress()?.plan?.milestones ?? []}
          {...(vm.progress()?.plan?.currentMilestone
            ? { currentMilestone: vm.progress()!.plan!.currentMilestone! }
            : {})}
          sessions={vm.progress()?.sessions ?? []}
          currentSessionId={vm.selectedSessionId() ?? ''}
          onNavigate={id => vm.openSession(id)}
        />
      </nav>
    </SessionCardServicesProvider>
  );
}
