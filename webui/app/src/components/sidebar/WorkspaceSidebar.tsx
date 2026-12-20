/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The left sidebar (specs/WebUI-PRD.md, WHOME-AREQ2/3), the same on the home
 * page and the task page: the top row (the fleet pulse strip and + New, which
 * starts a New Conversation) and the history search, then Manager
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

import { For, Match, Show, Switch, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import { planStateLabel, sessionStatusLabel } from '~/lib/session-status-label';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';

import { SessionCardServicesProvider } from '../../contexts/SessionCardServicesContext';
import { FleetDialog } from '../fleet-pulse/FleetDialog';
import {
  FleetPulseStrip,
  NewConversationButton,
  TOP_ROW_HEIGHT,
} from '../fleet-pulse/FleetPulseStrip';
import { StepUpPrompt } from '../data-access/StepUpPrompt';
import { LiveSessionCard } from '../task-feed/session/LiveSessionCard';
import {
  CARD_GRID,
  SESSION_CARD_FRAME,
  SESSION_CARD_SURFACE,
} from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { HistorySearch } from '@agent-harbor/webui-shared/components/task-details/HistorySearch';
import {
  PROGRESS_DOT_TRACK,
  ProgressDot,
  progressDotTone,
  type ProgressDotTone,
} from '@agent-harbor/webui-shared/components/task-details/ProgressDot';
import { TaskProgressViewer } from '@agent-harbor/webui-shared/components/task-details/TaskProgressViewer';
import { SIGN_IN_COMMAND } from '../../lib/chat-history-access';
import { formatRelativeAge } from '../../lib/chat-history-time';
import { Present } from '@agent-harbor/webui-shared/components/common/Present';
import { sessionNameTitle } from '@agent-harbor/webui-shared/lib/session-handle';
import type {
  CampaignNode,
  ConversationNode,
  InitiativeNode,
  SessionNode,
} from '../../pages/home/home-tree';
import { latestActivity } from '../../pages/home/home-tree';
import type { ChatHistorySessionItemDto } from '../../pages/task-details/history-types';
import {
  progressFraction,
  progressText,
  type PlanProgress,
} from '@agent-harbor/webui-shared/viewmodel/milestone-vm';
import type { WorkspaceSidebarVM } from './workspace-sidebar-vm';
import { SIDEBAR_HEADING } from './sidebar-heading';
import {
  campaignProgress,
  countSessions,
  forestHas,
  initiativeProgress,
  initiativeSessions,
  sessionProgress,
  sessionsProgress,
} from './workspace-tree';

/** One indentation step of a nested session. */
const INDENT_PX = 14;

/**
 * A group's blocks: a list of rows, then (from a 600 px sidebar, `vm.cards()`)
 * cards on the dashboard's masonry card grid (`CARD_GRID`). Rows sit flush,
 * so every row kind has the same 32 px pitch (LSB-38).
 */
const gridClass = (vm: WorkspaceSidebarVM) =>
  vm.cards() ? `px-inset-panel ${CARD_GRID}` : 'px-inset-panel';

/**
 * A card that is not a session's (a conversation, an initiative, a history
 * entry): the dashboard session card's frame around the sidebar's rows.
 */
function CardFrame(props: { kind: string; id: string; children: JSX.Element }): JSX.Element {
  return (
    <div
      class={`${SESSION_CARD_FRAME} ${SESSION_CARD_SURFACE} space-y-0.5 p-1!`}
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
 * The selected row's cue (LSB-20): a brand-tinted fill edged all round by a
 * 1 px brand outline (≥ 3:1), with the heading colour for its title, and a
 * fainter brand tint for a collapsed row whose
 * hidden sub-tree holds the selection (LSB-21); no edge accent bar
 * (Design-System.md, "No … accent bars"). Hover is the plain
 * `--surface-hover` fill, focus a 2 px brand ring round the row: the three
 * never look alike. The selected card has the same cue
 * (`SESSION_CARD_SELECTED`), so the sidebar has one selection style.
 */
const ROW_SELECTED = 'bg-brand/12 shadow-[inset_0_0_0_1px_var(--brand-primary)]';

/**
 * One row of the sidebar, whatever it shows. Its title is a button stretched
 * over the row (its `::after` covers it), so a click anywhere opens it; the
 * pie and the count pill sit above it as buttons of their own.
 */
function Row(props: {
  node: 'conversation' | 'initiative' | 'campaign' | 'session' | 'history';
  id: string;
  title: string;
  /** The title's tooltip, when it says more than the title (default: the title). */
  tooltip?: string;
  /**
   * What the tooltip adds to the title, as the title's accessible description
   * (`aria-describedby`): a tooltip reaches only a pointer, so keyboard, touch
   * and screen-reader users get the host and the old title of a named session
   * this way.
   */
  description?: string;
  depth?: number;
  selected?: boolean;
  /** A collapsed row whose hidden sessions hold the selection. */
  holdsSelection?: boolean;
  mono?: boolean;
  bold?: boolean;
  /**
   * The title wraps instead of being cut: a session's name is never truncated
   * (operator, 2026-11-30), since it is what the operator matches against the
   * tmux window.
   */
  wrap?: boolean;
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
      // One row height for every kind (LSB-38): 32 px, whatever its trailing
      // control (a count pill, a pie, a date), unless it has a second line.
      class={`relative flex min-h-8 w-full min-w-0 flex-col justify-center rounded-lg px-3 py-1.5 transition-colors duration-fast ${
        props.selected
          ? ROW_SELECTED
          : props.holdsSelection
            ? 'bg-brand/[0.05] hover:bg-surface-hover'
            : 'hover:bg-surface-hover'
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
          class={`min-w-0 flex-1 cursor-pointer ${
            props.wrap ? '[overflow-wrap:anywhere]' : 'truncate'
          } text-start text-xs after:absolute after:inset-0 after:rounded-lg focus-ring-after ${
            props.mono ? 'font-mono' : ''
          } ${props.bold ? 'font-semibold' : ''} ${
            props.selected ? `text-heading ${props.bold ? '' : 'font-medium'}` : 'text-secondary'
          }`}
          title={props.tooltip ?? props.title}
          aria-current={props.selected ? 'page' : undefined}
          aria-describedby={props.description ? `sidebar-row-desc-${props.id}` : undefined}
          dir="auto"
          data-row-title
          onClick={() => props.onOpen()}
        >
          {props.title}
        </button>
        <Show when={props.description}>
          {description => (
            <span id={`sidebar-row-desc-${props.id}`} class="sr-only">
              {description()}
            </span>
          )}
        </Show>
        {props.trailing}
      </div>
      {props.second}
    </div>
  );
}

/** A campaign's or initiative's pie label: its title and its state. */
function campaignPieLabel(title: string, rawState: string): string {
  const state = planStateLabel(rawState);
  return format(
    t({
      comment:
        "A plan row's pie: title is the campaign or initiative, state its state such as Running",
    })`${title} (${state})`,
  );
}

/**
 * The progress pie of a row: a button that opens the progress popup. Its arc
 * counts deliverables (milestones when they are not known); its tooltip and
 * name give both ratios (WHOME-AREQ8).
 */
function ProgressPie(props: {
  tone: ProgressDotTone;
  progress: PlanProgress;
  label: string;
  testId: string;
  onOpen: () => void;
}): JSX.Element {
  const name = () => progressText(props.progress);
  const tooltip = () => {
    const label = props.label;
    const progress = name();
    return format(
      t({
        comment:
          "A progress pie's tooltip: label names the row (a session, campaign or branch), progress gives its ratios",
      })`${label} · ${progress}: show the milestones`,
    );
  };
  return (
    <button
      type="button"
      class="relative z-10 -m-1 flex flex-none cursor-pointer items-center justify-center rounded p-1 hover:bg-surface-hover focus-ring"
      aria-label={name()}
      title={tooltip()}
      onClick={event => {
        event.stopPropagation();
        props.onOpen();
      }}
    >
      <ProgressDot
        tone={props.tone}
        fraction={progressFraction(props.progress)}
        title={name()}
        testId={props.testId}
      />
    </button>
  );
}

/**
 * The number of sub-sessions under a row (every session of its sub-tree),
 * drawn when there is more than one; a click collapses or expands the whole
 * sub-tree (the operator, 2026-11-19).
 */
function SubSessionCount(props: { count: number; open: boolean; onToggle: () => void }) {
  const countLabel = () => {
    const count = props.count;
    return format(tn('{$count} sub-session', '{$count} sub-sessions', { count }));
  };
  // A 24 px target (LSB-15, WUI-HF-7; `-my-1` keeps the row's height) that
  // shows its extent on hover, round a 20 px pill: an 11 px numeral and a
  // chevron, filled and pointing forward (mirrored in an RTL layout) while
  // the sub-tree is collapsed, an outline pointing down while it is shown.
  return (
    <button
      type="button"
      class="group relative z-10 -my-1 -me-1 flex h-6 min-w-6 flex-none cursor-pointer items-center justify-center rounded-md px-0.5 hover:bg-surface-hover focus-ring"
      aria-expanded={props.open}
      aria-label={countLabel()}
      title={props.open ? format(t`Collapse the sub-tree`) : format(t`Expand the sub-tree`)}
      data-testid="sidebar-subsession-count"
      data-open={props.open ? 'true' : 'false'}
      onClick={event => {
        event.stopPropagation();
        props.onToggle();
      }}
    >
      <span
        class={`flex h-5 min-w-5 items-center justify-center gap-0.5 rounded-full px-1.5 text-[11px] leading-none font-semibold tabular-nums transition-colors group-hover:text-brand ${
          props.open ? 'bg-surface-hover text-secondary' : 'bg-bdr-interactive text-heading'
        }`}
      >
        {props.count}
        <svg
          class={`h-2.5 w-2.5 transition-transform ${props.open ? 'rotate-90' : 'rtl:-scale-x-100'}`}
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="2"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M6 4l4 4-4 4" />
        </svg>
      </span>
    </button>
  );
}

/** A one-line notice at the top of the list (LSB-26/27), in the error or the success tone. */
const NOTICE =
  'mx-2 mt-2 flex items-start justify-between gap-2 rounded-lg border px-3 py-2 text-xs text-primary';
const NOTICE_ERROR = 'border-status-error/60 bg-status-error/[0.08]';
const NOTICE_SUCCESS = 'border-status-success/60 bg-status-success/[0.08]';

/** Placeholder rows while the tree's reads are pending. */
function LoadingRows() {
  return (
    // At the rows' 32 px rhythm, a ring where the pie goes and a bar where the
    // title goes, so nothing shifts when the rows arrive (LSB-24).
    <div class="space-y-0.5 px-2" data-testid="home-tree-loading" aria-label={format(t`Loading`)}>
      <For each={['w-3/4', 'w-1/2', 'w-2/3']}>
        {width => (
          <div class="flex h-8 items-center gap-2 px-3 motion-safe:animate-pulse">
            <span class="h-2.5 w-2.5 flex-none rounded-full border-[1.5px] border-bdr-interactive" />
            <span class={`h-3 rounded bg-surface-skeleton ${width}`} />
          </div>
        )}
      </For>
    </div>
  );
}

function GroupHeading(props: { title: string }) {
  return <h3 class={`${SIDEBAR_HEADING} px-4 pt-4 pb-1.5`}>{props.title}</h3>;
}

/**
 * Whether a row's sub-tree is shown: the count, which toggles it, is drawn
 * only when more than one session is under the row (WHOME-AREQ8: "when the
 * row has more than one active session under it"), so a lone sub-session is
 * always shown, as before 2026-11-19's batch.
 */
function subtreeShown(vm: WorkspaceSidebarVM, key: string, count: number): boolean {
  return count <= 1 || vm.isExpanded(key);
}

/** The sessions under a row, each with its own sub-tree, unless the row is collapsed. */
function Nested(props: {
  expandKey: string;
  sessions: SessionNode[];
  depth: number;
  vm: WorkspaceSidebarVM;
}): JSX.Element {
  return (
    <Show when={subtreeShown(props.vm, props.expandKey, countSessions(props.sessions))}>
      <For each={props.sessions}>
        {node => <SessionRow node={node} depth={props.depth} vm={props.vm} />}
      </For>
    </Show>
  );
}

/** Whether a collapsed row's hidden sub-tree holds the selection. */
function holdsHidden(vm: WorkspaceSidebarVM, key: string, sessions: SessionNode[]): boolean {
  return (
    !subtreeShown(vm, key, countSessions(sessions)) && forestHas(sessions, vm.selectedSessionId())
  );
}

/**
 * A session row: its pie, its title and the number of its sub-sessions (the
 * operator, 2026-11-19: a row shows only these). A session holding a handle is
 * titled by the handle's name part, the fleet's tmux window name, never
 * truncated; its host and its description (today's title) are in the tooltip
 * (operator, 2026-11-30, amending WSID-AREQ1). A session without one, or whose
 * handle moved on, keeps its title, with a superseded handle in the tooltip.
 */
function SessionRow(props: {
  node: SessionNode;
  depth: number;
  vm: WorkspaceSidebarVM;
  /** A History row: it ends with its last activity's relative date (`3d`, `2w`). */
  history?: boolean;
}): JSX.Element {
  const vm = props.vm;
  const count = () => countSessions(props.node.children);
  const label = () =>
    props.node.kind === 'observed'
      ? format(t`Observed sub-agent`)
      : sessionStatusLabel(props.node.status);
  const named = () => {
    const handle = props.node.handle;
    return handle && !handle.superseded ? handle : undefined;
  };
  const title = () => sessionNameTitle(props.node.handle, props.node.title, 'name');
  const tooltip = () => {
    const handle = props.node.handle;
    if (!handle) return props.node.title;
    if (!handle.superseded) return `${handle.text}\n${props.node.title}`;
    const handleText = handle.text;
    const superseded = format(
      t({
        comment: 'The second line of a session row tooltip; handleText is a session handle',
      })`${handleText} (this session no longer holds the handle)`,
    );
    return `${props.node.title}\n${superseded}`;
  };
  return (
    <>
      <Row
        node="session"
        id={props.node.id}
        title={title()}
        tooltip={tooltip()}
        {...(named() ? { description: tooltip() } : {})}
        depth={props.depth}
        mono
        wrap={named() !== undefined}
        selected={props.node.id === vm.selectedSessionId()}
        holdsSelection={holdsHidden(vm, props.node.id, props.node.children)}
        class={props.node.kind === 'observed' ? 'italic' : ''}
        attrs={{
          'data-kind': props.node.kind ?? 'session',
          'data-status': props.node.status,
          'data-handle': props.node.handle?.text,
        }}
        leading={
          <Show
            when={sessionProgress(props.node)}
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
                progress={progress()}
                label={props.node.title}
                testId="session-progress-dot"
                onOpen={() => vm.openProgress({ kind: 'session', session: props.node })}
              />
            )}
          </Show>
        }
        trailing={
          <>
            <Show when={count() > 1}>
              <SubSessionCount
                count={count()}
                open={vm.isExpanded(props.node.id)}
                onToggle={() => vm.toggleExpanded(props.node.id)}
              />
            </Show>
            <Show when={props.history}>
              <RelativeAge at={latestActivity([props.node])} vm={vm} />
            </Show>
          </>
        }
        onOpen={() => vm.openSession(props.node.id)}
      />
      <Nested
        expandKey={props.node.id}
        sessions={props.node.children}
        depth={props.depth + 1}
        vm={vm}
      />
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
  const count = () => countSessions(props.node.children);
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
        footer={
          // The sessions nested under it, inside its frame (LSB-31).
          props.node.children.length > 0 ? (
            <>
              <Show when={count() > 1}>
                <div class="flex items-center gap-2 px-3 py-0.5 text-[11px] text-secondary">
                  <SubSessionCount
                    count={count()}
                    open={vm.isExpanded(props.node.id)}
                    onToggle={() => vm.toggleExpanded(props.node.id)}
                  />
                  {format(
                    t({
                      comment:
                        'Follows the count of sub-sessions under a session card (always more than one)',
                    })`sub-sessions`,
                  )}
                </div>
              </Show>
              <Nested expandKey={props.node.id} sessions={props.node.children} depth={0} vm={vm} />
            </>
          ) : undefined
        }
      />
    </div>
  );
}

/** A top-level session: its card when the sidebar shows cards, else its row. */
function TopSession(props: {
  node: SessionNode;
  vm: WorkspaceSidebarVM;
  history?: boolean;
}): JSX.Element {
  return (
    <Show
      when={props.vm.cards()}
      fallback={
        <SessionRow node={props.node} depth={0} vm={props.vm} history={props.history ?? false} />
      }
    >
      <SessionCardBlock node={props.node} vm={props.vm} />
    </Show>
  );
}

/**
 * The pie of a conversation row: yellow while something in it waits on the
 * operator (proposed AREQs, open feedback requests), neutral otherwise.
 */
function conversationTone(node: ConversationNode): ProgressDotTone {
  if (node.badge > 0) return 'waiting';
  return node.state === 'settled' ? 'done' : 'idle';
}

/**
 * A Manager conversation row, as a session row looks (WHOME-AREQ8: the pie
 * and the title; the operator, 2026-11-19): no badge, no origin tag, no
 * unread marker. What waits on the operator is the pie's yellow and its
 * tooltip.
 */
function ConversationRow(props: { node: ConversationNode; vm: WorkspaceSidebarVM }) {
  const label = () => {
    const count = props.node.badge;
    if (count > 0) {
      return format(tn('{$count} waiting on you', '{$count} waiting on you', { count }));
    }
    return props.node.state === 'settled'
      ? format(t({ ctx: 'conversation state' })`Settled`)
      : format(t({ ctx: 'conversation state' })`Active`);
  };
  return (
    <Row
      node="conversation"
      id={props.node.id}
      title={props.node.title}
      selected={props.node.id === props.vm.selectedConversationId()}
      class={props.node.state === 'settled' ? '[&_[data-row-title]]:text-muted' : ''}
      attrs={{ 'data-state': props.node.state }}
      leading={<ProgressDot tone={conversationTone(props.node)} title={label()} />}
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
  const count = () => countSessions(props.campaign.sessions);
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
            tone={progressDotTone(props.campaign.state)}
            progress={campaignProgress(props.campaign)}
            label={campaignPieLabel(props.campaign.title, props.campaign.state)}
            testId="campaign-progress-dot"
            onOpen={() => vm.openProgress({ kind: 'campaign', campaign: props.campaign })}
          />
        }
        trailing={
          <Show when={count() > 1}>
            <SubSessionCount
              count={count()}
              open={vm.isExpanded(key())}
              onToggle={() => vm.toggleExpanded(key())}
            />
          </Show>
        }
        onOpen={() => vm.openProgress({ kind: 'campaign', campaign: props.campaign })}
      />
      <Nested expandKey={key()} sessions={props.campaign.sessions} depth={2} vm={vm} />
    </>
  );
}

/**
 * One row of Active branches (`InitiativeNode`): a plan (titled by its branch,
 * the plan in the tooltip, a pie per campaign under it), a branch with
 * sessions and no plan (titled by its name, a pie only when a session reports
 * progress), or the sessions of a working directory with no known branch.
 * The row shows only its pie, its title and the number of sub-sessions under
 * it (the operator, 2026-11-19, restoring the look before 2026-11-19's batch
 * without its numbers); the count collapses or expands the whole sub-tree,
 * campaigns included.
 */
function InitiativeBlock(props: { node: InitiativeNode; vm: WorkspaceSidebarVM }) {
  const vm = props.vm;
  const kind = () => props.node.kind ?? 'plan';
  const sessions = () => props.node.sessions ?? [];
  const subtreeKey = () => `${props.node.id}/sessions`;
  const count = () => countSessions(initiativeSessions(props.node));
  const hasPlan = () => props.node.campaigns.length > 0;
  // The branch, repo-qualified when ambiguous, titles the row (the operator,
  // 2026-11-18: "let the top level item be an actual branch name"; WHOME-AREQ2);
  // a plan's title goes to the tooltip. A plan whose campaigns name no one
  // branch keeps its title.
  const branch = () => props.node.branchLabel ?? props.node.branch;
  const planBranch = () => (kind() === 'plan' ? branch() : undefined);
  const title = () => planBranch() ?? props.node.title;
  const tooltip = () => {
    const shownBranch = planBranch();
    if (!shownBranch) return props.node.title;
    const plan = props.node.title;
    return `${shownBranch}\n${format(t({ comment: 'plan is the title of a plan' })`Plan: ${plan}`)}`;
  };
  // A plan-less branch draws a pie only when a session under it reports progress.
  const branchSessionsProgress = () => (hasPlan() ? null : sessionsProgress(sessions()));
  // Waiting while a session under it waits on the operator, else its own state.
  const state = () => (props.node.inbox > 0 ? 'waiting' : props.node.state);
  const open = () => subtreeShown(vm, subtreeKey(), count());
  const holds = () => !open() && forestHas(initiativeSessions(props.node), vm.selectedSessionId());
  // Widened, a branch with no plan and one session is that session's card
  // alone (the card names its branch): no branch-only box beside it.
  const lone = () =>
    vm.cards() && !hasPlan() && sessions().length === 1 ? sessions()[0] : undefined;
  const pie = (p: PlanProgress) => (
    <ProgressPie
      tone={progressDotTone(state())}
      progress={p}
      label={campaignPieLabel(title(), state())}
      testId="initiative-progress-dot"
      onOpen={() => vm.openProgress({ kind: 'initiative', initiative: props.node })}
    />
  );
  return (
    <Show
      when={!lone()}
      fallback={
        <Present when={lone()}>{node => <SessionCardBlock node={node()} vm={vm} />}</Present>
      }
    >
      <div
        class={vm.cards() ? `${SESSION_CARD_FRAME} ${SESSION_CARD_SURFACE} space-y-0.5 p-1!` : ''}
        data-block="initiative"
        data-kind={kind()}
        data-id={props.node.id}
        data-branch={branch()}
        data-testid={vm.cards() ? 'sidebar-card' : undefined}
        data-card={vm.cards() ? 'initiative' : undefined}
      >
        <Row
          node="initiative"
          id={props.node.id}
          title={title()}
          tooltip={tooltip()}
          bold={kind() !== 'workdir'}
          mono={kind() === 'branch' || planBranch() !== undefined}
          class={kind() === 'workdir' ? '[&_[data-row-title]]:text-muted' : ''}
          holdsSelection={holds()}
          attrs={{ 'data-state': props.node.state, 'data-kind': kind() }}
          leading={
            <Show
              when={hasPlan()}
              fallback={
                <Show
                  when={branchSessionsProgress()}
                  fallback={
                    <span
                      class="h-2.5 w-2.5 flex-none rounded-full border-[1.5px]"
                      style={{ 'border-color': PROGRESS_DOT_TRACK }}
                      aria-hidden="true"
                    />
                  }
                >
                  {p => pie(p())}
                </Show>
              }
            >
              {pie(initiativeProgress(props.node) ?? { milestones: { done: 0, total: 0 } })}
            </Show>
          }
          trailing={
            <Show when={count() > 1}>
              <SubSessionCount
                count={count()}
                open={open()}
                onToggle={() => vm.toggleExpanded(subtreeKey())}
              />
            </Show>
          }
          onOpen={() => vm.openProgress({ kind: 'initiative', initiative: props.node })}
        />
        <Show when={open()}>
          <For each={props.node.campaigns}>
            {campaign => <CampaignRow initiative={props.node} campaign={campaign} vm={vm} />}
          </For>
          {/* Widened, the branch's sessions are the dashboard's cards inside
              its card (LSB-31), else its rows. */}
          <Show
            when={vm.cards()}
            fallback={
              <For each={sessions()}>{node => <SessionRow node={node} depth={1} vm={vm} />}</For>
            }
          >
            <Show when={sessions().length > 0}>
              <div class="space-y-2 p-1 pt-1.5">
                <For each={sessions()}>{node => <SessionCardBlock node={node} vm={vm} />}</For>
              </div>
            </Show>
          </Show>
        </Show>
      </div>
    </Show>
  );
}

/** A row's clickable tag: above the row's stretched title button. */
const TAG_BUTTON = 'relative z-10 cursor-pointer rounded hover:text-brand focus-ring';

/**
 * The relative date a History row ends with (`3d`, `2w`; operator,
 * 2026-11-21), from its last activity; the full time is its tooltip. Nothing
 * when the time is unknown.
 */
function RelativeAge(props: { at: string | null | undefined; vm: WorkspaceSidebarVM }) {
  const tooltip = () => {
    const time = new Date(props.at ?? '').toLocaleString();
    return format(t({ comment: 'time is a date and time' })`Last activity ${time}`);
  };
  return (
    <Present when={formatRelativeAge(props.at, props.vm.now())}>
      {label => (
        <time
          class="flex-none font-mono text-[10px] text-muted"
          dateTime={props.at ?? undefined}
          title={tooltip()}
          data-testid="sidebar-row-age"
        >
          {label()}
        </time>
      )}
    </Present>
  );
}

/** A history entry the tree does not hold: a chat, or a coding session the history index found. */
function HistoryEntryRow(props: { item: ChatHistorySessionItemDto; vm: WorkspaceSidebarVM }) {
  const chat = () => props.item.sessionKind === 'chat';
  // The label shows the account email, else the browser profile, so the filter follows suit.
  const account = () => props.item.accountEmail || props.item.profileName || null;
  // The filter itself (`provider:claude`) is the filter language's syntax, never translated.
  const filterTooltip = (filter: string) =>
    format(
      t({ comment: 'filter is a search filter such as provider:claude' })`Filter by ${filter}`,
    );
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
        <Show
          when={chat()}
          fallback={<ProgressDot tone="done" title={format(t`Finished session`)} />}
        >
          <span
            class="h-2.5 w-2.5 flex-none rounded-full bg-brand/70"
            role="img"
            aria-label={format(t`Chat session`)}
            title={format(t`Chat session`)}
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
                title={filterTooltip(`provider:${provider().toLowerCase()}`)}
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
          <RelativeAge at={props.item.updatedAt} vm={props.vm} />
        </>
      }
      second={
        <>
          <Show when={account()}>
            {label => (
              <div class="mt-0.5 ms-4 flex min-w-0">
                <button
                  type="button"
                  class={`truncate text-start font-mono text-[10px] text-muted ${TAG_BUTTON}`}
                  dir="auto"
                  title={
                    props.item.accountEmail
                      ? filterTooltip(`account:${props.item.accountEmail}`)
                      : filterTooltip(`profile:${props.item.profileName ?? ''}`)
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
            <div class="mt-0.5 ms-4 line-clamp-2 text-[10px] text-muted" dir="auto">
              {props.item.snippet}
            </div>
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
          class={`rounded-lg border ${SESSION_CARD_SURFACE} px-3 py-2 text-xs text-secondary`}
        >
          <p class="font-medium text-primary">{format(t`Sign in to see your history`)}</p>
          <p class="mt-1">
            {format(
              t`This window is not signed in to the Agent Harbor daemon, so it cannot show past sessions and chats.`,
            )}{' '}
            {format(t`To open a signed-in window, run this command in a terminal:`)}{' '}
            <code class="font-mono" dir="ltr">
              {SIGN_IN_COMMAND}
            </code>
          </p>
        </div>
      </Show>
      <Present when={stale()}>
        {text => (
          <div
            role="status"
            data-testid="sessions-list-stale"
            class={`flex items-center justify-between gap-2 rounded-lg border ${SESSION_CARD_SURFACE} px-3 py-2 text-xs text-secondary`}
          >
            <span>{text()}</span>
            <button
              type="button"
              data-testid="sessions-list-retry"
              class="rounded px-2 py-1 font-medium text-brand hover:bg-surface-hover"
              onClick={() => vm.retryHistory()}
            >
              {format(t`Retry`)}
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
  // The button that opened the progress popup (a row's pie, or a plan's or
  // campaign's title): the popup opens under it (LSB-35). Recorded as the
  // click goes down to it, before its handler opens the popup.
  const [progressAnchor, setProgressAnchor] = createSignal<HTMLElement>();
  const recordAnchor = (event: MouseEvent) => {
    const button = (event.target as Element | null)?.closest?.('button');
    if (button) setProgressAnchor(button);
  };
  onMount(() => {
    if (!nav) return;
    nav.addEventListener('click', recordAnchor, true);
    onCleanup(() => nav?.removeEventListener('click', recordAnchor, true));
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
        aria-label={format(t`Conversations, active branches and history`)}
        class="flex h-full min-h-0 flex-col"
        data-testid="left-sidebar"
        data-cards={vm.cards() ? '' : undefined}
      >
        {/* No rule under the header: the filter box's own edge ends it (one
            boundary per separation, Design-System.md "Borders"). The header
            band is `--spacing-sidebar-header` tall, as the right sidebar's tab
            bar, so both filter boxes below sit at the same height (LSB-52,
            RSB-1). */}
        <div class="flex h-sidebar-header flex-none px-inset-panel pt-inset-panel">
          {/* The top row (specs/Fleet-Balance/Fleet-Summary.md § WebUI
              presentation): the fleet pulse strip's tiles, then + New at the
              right, as tall as the band leaves (the band less its top inset,
              `TOP_ROW_HEIGHT`). The row is the strip's container, so its
              cells follow the sidebar's width. */}
          <div
            class={`@container/pulse flex ${TOP_ROW_HEIGHT} min-w-0 flex-1 items-stretch gap-pulse`}
            data-testid="sidebar-top-row"
          >
            <Show when={vm.fleet}>
              {fleet => (
                <>
                  <FleetPulseStrip vm={fleet()} />
                  <Show when={fleet().isOpen()}>
                    <FleetDialog vm={fleet()} />
                  </Show>
                </>
              )}
            </Show>
            <NewConversationButton
              onClick={() => vm.newConversation()}
              selected={vm.newSelected()}
              wide={!vm.fleet}
            />
          </div>
        </div>
        <div class="p-inset-panel">
          <HistorySearch
            value={vm.query()}
            onChange={value => vm.setQuery(value)}
            facets={vm.facets()}
            placeholder={format(t`Filter branches… Type ? for help`)}
          />
        </div>

        <div class="flex-1 overflow-y-auto pb-4">
          <Present when={vm.notice()}>
            {notice => (
              <div
                class={`${NOTICE} ${notice().kind === 'error' ? NOTICE_ERROR : NOTICE_SUCCESS}`}
                role="status"
                data-testid="sidebar-notice"
              >
                <span class="min-w-0 flex-1">{notice().message}</span>
                <button
                  type="button"
                  class="btn btn-ghost btn-sm -my-0.5 w-6 px-0!"
                  aria-label={format(t`Dismiss`)}
                  title={format(t`Dismiss`)}
                  onClick={() => vm.dismissNotice()}
                >
                  ×
                </button>
              </div>
            )}
          </Present>
          {/* A failed read (LSB-26): the last good lists stay below it. */}
          <Present when={vm.error()}>
            {error => (
              <div class={`${NOTICE} ${NOTICE_ERROR}`} role="alert" data-testid="sidebar-error">
                {/* What failed in words; the request and its status in the tooltip. */}
                <div class="min-w-0 flex-1" title={error().detail}>
                  <p class="font-medium">{error().title}</p>
                  <p class="mt-0.5 text-xs text-secondary" data-testid="sidebar-error-summary">
                    {error().summary}
                  </p>
                </div>
                <button
                  type="button"
                  class="btn btn-secondary btn-sm -my-0.5"
                  data-testid="sidebar-retry"
                  onClick={() => void vm.refresh()}
                >
                  {format(t`Retry`)}
                </button>
              </div>
            )}
          </Present>

          <section data-group="conversations">
            <GroupHeading title={format(t`Conversations`)} />
            <Show when={!vm.loaded()}>
              <LoadingRows />
            </Show>
            <Show when={vm.loaded() && conversationCount() === 0}>
              <p class="px-4 text-xs text-muted">
                {vm.error()?.failed.has('conversations')
                  ? format(t`Unavailable.`)
                  : format(t`No conversations yet. Start one with New above.`)}
              </p>
            </Show>
            {/* Widened, the conversations are one card of rows (not a card per
                one-line conversation). */}
            <div class={gridClass(vm)}>
              <Show when={conversationCount() > 0}>
                <Block vm={vm} kind="conversation" id="conversations">
                  <For
                    each={[...vm.tree().conversations.active, ...vm.tree().conversations.settled]}
                  >
                    {c => <ConversationRow node={c} vm={vm} />}
                  </For>
                </Block>
              </Show>
            </div>
          </section>

          <section data-group="initiatives">
            <GroupHeading title={format(t`Active Branches`)} />
            <Show
              when={vm.tree().initiatives.length > 0}
              fallback={
                <Show
                  when={!vm.loaded()}
                  fallback={
                    <p class="px-4 text-xs text-muted">
                      {vm.error()?.failed.has('initiatives')
                        ? format(t`Unavailable.`)
                        : format(
                            t`No active branches yet. They appear here once the Manager starts work.`,
                          )}
                    </p>
                  }
                >
                  <LoadingRows />
                </Show>
              }
            >
              <div class={gridClass(vm)}>
                <For each={shownInitiatives()}>{i => <InitiativeBlock node={i} vm={vm} />}</For>
              </div>
              <Show when={vm.tree().initiatives.length > vm.initiativesShown}>
                <button
                  type="button"
                  class="mx-4 mt-1 text-[11px] text-brand hover:underline"
                  data-testid="home-tree-initiatives-all"
                  onClick={() => vm.toggleAllInitiatives()}
                >
                  {(() => {
                    if (vm.allInitiatives()) return format(t`Show fewer`);
                    const count = vm.tree().initiatives.length;
                    return format(
                      tn('Show all {$count} active branch', 'Show all {$count} active branches', {
                        count,
                      }),
                    );
                  })()}
                </button>
              </Show>
            </Show>
          </section>

          <section data-group="history">
            <button
              type="button"
              class="flex min-h-6 w-full cursor-pointer items-center gap-1.5 px-4 pt-4 pb-1.5 text-start"
              aria-expanded={vm.historyOpen()}
              data-testid="sidebar-history-toggle"
              onClick={() => vm.toggleHistory()}
            >
              <span
                class={`text-[10px] text-secondary transition-transform duration-fast ${vm.historyOpen() ? 'rotate-90' : 'rtl:-scale-x-100'}`}
                aria-hidden="true"
              >
                ▶
              </span>
              <span class={SIDEBAR_HEADING}>
                {(() => {
                  const count = vm.historyRows().length;
                  return format(
                    t({
                      comment: 'The History group heading; count is the number of its rows',
                    })`History (${count})`,
                  );
                })()}
              </span>
            </button>
            <Show when={vm.historyOpen()}>
              <HistoryNotices vm={vm} />
              <div class={gridClass(vm)}>
                <For each={vm.historyRows()}>
                  {row => (
                    <Switch>
                      <Match when={row.kind === 'session' ? row.node : undefined}>
                        {node => <TopSession node={node()} vm={vm} history />}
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
                <p class="px-4 text-xs text-muted" data-testid="sidebar-history-empty">
                  {vm.query()
                    ? format(t`No session matches the search.`)
                    : format(t`No finished sessions.`)}
                </p>
              </Show>
            </Show>
          </section>
        </div>

        <TaskProgressViewer
          anchor={progressAnchor()}
          isOpen={vm.progress() !== null}
          onClose={() => vm.closeProgress()}
          taskName={vm.progress()?.title ?? ''}
          milestones={vm.progress()?.plan?.milestones ?? []}
          progress={vm.progress()?.plan?.progress}
          {...(vm.progress()?.plan?.currentMilestone
            ? { currentMilestone: vm.progress()!.plan!.currentMilestone! }
            : {})}
          sessions={vm.progress()?.sessions ?? []}
          currentSessionId={vm.selectedSessionId() ?? ''}
          onNavigate={id => vm.openSession(id)}
          {...(() => {
            const prog = vm.progress();
            if (!prog || prog.sessions.length === 0) return {};
            const ids = prog.sessions.map(s => s.id).join(',');
            const params = new URLSearchParams({ sessions: ids });
            if (prog.title) params.set('title', prog.title);
            return { replayInCanvasHref: `/replay/canvas?${params.toString()}` };
          })()}
        />
      </nav>
    </SessionCardServicesProvider>
  );
}
