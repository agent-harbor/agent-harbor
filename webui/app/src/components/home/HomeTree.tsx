/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's left tree (specs/WebUI-PRD.md, WHOME-AREQ2 and WHOME-AREQ3):
 * Manager conversations, initiatives with a progress pie per campaign, their
 * sessions and sub-sessions, Other sessions and a collapsed History. The
 * header's full-screen button opens the dashboard. Renders only what it is
 * given; every click is a callback.
 */

import { For, Show, type JSX } from 'solid-js';

import { ProgressDot, type ProgressDotTone } from '../task-details/ProgressDot';
import { TaskListItem } from '../task-details/TaskListItem';
import { taskListStatus } from '../../pages/home/home-tree';
import type {
  ConversationNode,
  HomeTree as HomeTreeData,
  InitiativeNode,
  SessionNode,
} from '../../pages/home/home-tree';

export interface HomeTreeProps {
  tree: HomeTreeData;
  selectedConversationId?: string | undefined;
  isExpanded: (id: string) => boolean;
  onToggle: (id: string) => void;
  historyOpen: boolean;
  onToggleHistory: () => void;
  /** How many initiatives show before "Show all". */
  initiativesShown: number;
  allInitiatives: boolean;
  onToggleAllInitiatives: () => void;
  onNewConversation: () => void;
  onOpenConversation: (id: string) => void;
  onOpenSession: (id: string) => void;
  onFullScreen: () => void;
  /** The tree's first reads have not settled yet. */
  loading?: boolean;
}

/** The colour a campaign's or an initiative's state gives its dot. */
const STATE_TONE: Record<string, ProgressDotTone> = {
  running: 'running',
  provisioning: 'starting',
  queued: 'idle',
  paused: 'waiting',
  pausing: 'waiting',
  waiting: 'waiting',
  failed: 'failed',
  stalled: 'failed',
  completed: 'done',
  finished: 'done',
  planned: 'idle',
};

const tone = (state: string): ProgressDotTone => STATE_TONE[state] ?? 'idle';

const fraction = (completed: number, total: number) => (total > 0 ? completed / total : 0);

function Badge(props: { count: number; label: string }) {
  return (
    <Show when={props.count > 0}>
      <span
        class="ml-auto shrink-0 rounded-full bg-amber-500/20 px-1.5 text-[10px] font-bold text-amber-300"
        title={props.label}
        aria-label={props.label}
        data-testid="tree-badge"
      >
        {props.count}
      </span>
    </Show>
  );
}

function Toggle(props: { open: boolean; onClick: () => void; label: string }) {
  return (
    <button
      type="button"
      class="flex h-4 w-4 shrink-0 items-center justify-center text-muted hover:text-primary"
      aria-expanded={props.open}
      aria-label={props.label}
      data-testid="tree-toggle"
      onClick={e => {
        e.stopPropagation();
        props.onClick();
      }}
    >
      <span class={`text-[9px] transition-transform ${props.open ? 'rotate-90' : ''}`}>▶</span>
    </button>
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

function GroupHeading(props: { title: string; children?: JSX.Element }) {
  return (
    <div class="flex items-center gap-2 px-3 pt-4 pb-1">
      <h3 class="text-[10px] font-bold tracking-wider text-muted uppercase">{props.title}</h3>
      {props.children}
    </div>
  );
}

function ConversationRow(props: { node: ConversationNode; selected: boolean; onOpen: () => void }) {
  return (
    <button
      type="button"
      class={`flex w-full items-center gap-2 rounded-md px-3 py-1.5 text-left text-xs transition-colors hover:bg-surface-hover ${
        props.selected ? 'bg-surface-hover text-heading' : 'text-primary'
      } ${props.node.state === 'settled' ? 'opacity-50' : ''}`}
      data-node="conversation"
      data-id={props.node.id}
      data-state={props.node.state}
      aria-current={props.selected ? 'page' : undefined}
      title={props.node.title}
      onClick={() => props.onOpen()}
    >
      <span
        class={`h-1.5 w-1.5 shrink-0 rounded-full ${props.node.unread ? 'bg-brand' : 'bg-transparent'}`}
        aria-hidden="true"
      />
      <Show when={props.node.unread}>
        <span class="sr-only">Unread: </span>
      </Show>
      <span class={`truncate ${props.node.unread ? 'font-semibold' : ''}`}>{props.node.title}</span>
      <Show when={props.node.origin !== 'operator'}>
        <span class="shrink-0 text-[9px] text-muted uppercase">{props.node.origin}</span>
      </Show>
      <Badge count={props.node.badge} label={`${props.node.badge} waiting on you`} />
    </button>
  );
}

/**
 * A session in the tree: the task page's `TaskListItem`, indented by depth,
 * with the tree's expand toggle and inbox badge around it.
 */
function SessionRow(props: { node: SessionNode; depth: number; tree: HomeTreeProps }): JSX.Element {
  const open = () => props.tree.isExpanded(props.node.id);
  return (
    <>
      <div
        class={`flex items-center gap-1 pr-2 ${props.node.kind === 'observed' ? 'italic' : ''}`}
        style={{ 'padding-left': `${4 + props.depth * 14}px` }}
        data-node="session"
        data-id={props.node.id}
        data-kind={props.node.kind ?? 'session'}
      >
        <Show when={props.node.children.length > 0} fallback={<span class="w-4 shrink-0" />}>
          <Toggle
            open={open()}
            onClick={() => props.tree.onToggle(props.node.id)}
            label={`Sub-sessions of ${props.node.title}`}
          />
        </Show>
        <div class="min-w-0 flex-1">
          <TaskListItem
            sessionId={props.node.id}
            prompt={props.node.title}
            status={taskListStatus(props.node.status)}
            {...(props.node.agent ? { agentName: props.node.agent } : {})}
            {...(props.node.progress && props.node.progress.total > 0
              ? {
                  progressPercent: Math.round(
                    fraction(props.node.progress.completed, props.node.progress.total) * 100,
                  ),
                  progressLabel: `${props.node.progress.completed}/${props.node.progress.total} milestones`,
                }
              : {})}
            onClick={id => props.tree.onOpenSession(id)}
          />
        </div>
        <Badge count={props.node.inbox} label="Waiting on you" />
      </div>
      <Show when={open()}>
        <For each={props.node.children}>
          {child => <SessionRow node={child} depth={props.depth + 1} tree={props.tree} />}
        </For>
      </Show>
    </>
  );
}

/**
 * A one-line tree row of an initiative or a campaign. Its progress is the
 * leading dot's pie (`ProgressDot`), not a fill or a bar (operator,
 * 2026-11-18).
 */
function ProgressRow(props: { title: string; class?: string; children: JSX.Element }): JSX.Element {
  return (
    <div class={`flex items-center gap-1.5 rounded-md ${props.class ?? ''}`} title={props.title}>
      {props.children}
    </div>
  );
}

function InitiativeRow(props: { node: InitiativeNode; tree: HomeTreeProps }) {
  const open = () => props.tree.isExpanded(props.node.id);
  const completed = () => props.node.campaigns.reduce((n, c) => n + c.completed, 0);
  const total = () => props.node.campaigns.reduce((n, c) => n + c.total, 0);
  // The initiative's dot: waiting while a session under it waits on the operator,
  // else its own state.
  const initiativeState = () => (props.node.inbox > 0 ? 'waiting' : props.node.state);
  return (
    <div
      data-node="initiative"
      data-id={props.node.id}
      class="px-1 @3xl:rounded-lg @3xl:border @3xl:border-bdr-subtle @3xl:bg-surface-card @3xl:p-1.5"
    >
      <ProgressRow
        title={`${props.node.title}: ${completed()}/${total()} milestones`}
        class="px-2 py-1 text-xs text-heading"
      >
        <Toggle
          open={open()}
          onClick={() => props.tree.onToggle(props.node.id)}
          label={`Campaigns of ${props.node.title}`}
        />
        <ProgressDot
          tone={tone(initiativeState())}
          fraction={fraction(completed(), total())}
          title={`${initiativeState()} · ${completed()}/${total()} milestones`}
          testId="initiative-progress-dot"
        />
        <span class="min-w-0 flex-1 truncate font-semibold">{props.node.title}</span>
        <Show when={props.node.undeliveredAreqs > 0}>
          <span
            class="shrink-0 text-[9px] text-muted"
            title="Approved AREQs of this initiative not shipped yet"
            data-testid="initiative-undelivered"
          >
            {props.node.undeliveredAreqs} undelivered
          </span>
        </Show>
        <span class="shrink-0 font-mono text-[9px] text-muted">
          {completed()}/{total()}
        </span>
        <Badge count={props.node.inbox} label="Sessions waiting on you" />
      </ProgressRow>
      <Show when={open()}>
        <For each={props.node.campaigns}>
          {campaign => {
            const key = `${props.node.id}/${campaign.id}`;
            return (
              <div data-node="campaign" data-id={campaign.id} class="pl-5">
                <ProgressRow
                  title={`${campaign.title}: ${campaign.completed}/${campaign.total} milestones, ${campaign.state}${
                    campaign.currentMilestone ? ` — ${campaign.currentMilestone}` : ''
                  }`}
                  class="py-1 pr-2 text-xs text-secondary"
                >
                  <Show
                    when={campaign.sessions.length > 0}
                    fallback={<span class="w-4 shrink-0" />}
                  >
                    <Toggle
                      open={props.tree.isExpanded(key)}
                      onClick={() => props.tree.onToggle(key)}
                      label={`Sessions of ${campaign.title}`}
                    />
                  </Show>
                  <ProgressDot
                    tone={tone(campaign.state)}
                    fraction={fraction(campaign.completed, campaign.total)}
                    title={`${campaign.state} · ${campaign.completed}/${campaign.total} milestones`}
                    testId="campaign-progress-dot"
                  />
                  <span class="min-w-0 flex-1 truncate">{campaign.title}</span>
                  <span class="shrink-0 font-mono text-[9px] text-muted">
                    {campaign.completed}/{campaign.total}
                  </span>
                </ProgressRow>
                <Show when={props.tree.isExpanded(key)}>
                  <For each={campaign.sessions}>
                    {s => <SessionRow node={s} depth={1} tree={props.tree} />}
                  </For>
                </Show>
              </div>
            );
          }}
        </For>
      </Show>
    </div>
  );
}

export function HomeTree(props: HomeTreeProps): JSX.Element {
  return (
    <nav
      aria-label="Conversations, initiatives and sessions"
      class="flex h-full flex-col"
      data-testid="home-tree"
    >
      <div class="flex items-center justify-between border-b border-bdr px-3 py-2">
        <span class="text-xs font-bold text-heading">Agent Harbor</span>
        <button
          type="button"
          class="rounded p-1 text-secondary hover:bg-surface-hover hover:text-heading"
          title="Full screen: the dashboard"
          aria-label="Full screen"
          data-testid="home-sidebar-fullscreen"
          onClick={() => props.onFullScreen()}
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
              d="M4 8V4h4M20 8V4h-4M4 16v4h4M20 16v4h-4"
            />
          </svg>
        </button>
      </div>

      <div class="flex-1 overflow-y-auto pb-4">
        <section data-group="conversations">
          <GroupHeading title="Conversations" />
          <button
            type="button"
            class={`mx-1 flex w-[calc(100%-0.5rem)] items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-brand hover:bg-surface-hover ${
              props.selectedConversationId ? '' : 'bg-surface-hover'
            }`}
            data-testid="home-tree-new-conversation"
            onClick={() => props.onNewConversation()}
          >
            <span class="font-bold">+</span> New conversation
          </button>
          <Show when={props.loading}>
            <LoadingRows />
          </Show>
          <Show
            when={
              !props.loading &&
              props.tree.conversations.active.length + props.tree.conversations.settled.length === 0
            }
          >
            <p class="px-3 pt-1 text-[11px] text-muted">No conversations yet.</p>
          </Show>
          <div class="px-1 @3xl:grid @3xl:grid-cols-2 @3xl:gap-1 @3xl:px-3 @6xl:grid-cols-3">
            <For each={props.tree.conversations.active}>
              {c => (
                <ConversationRow
                  node={c}
                  selected={c.id === props.selectedConversationId}
                  onOpen={() => props.onOpenConversation(c.id)}
                />
              )}
            </For>
            <For each={props.tree.conversations.settled}>
              {c => (
                <ConversationRow
                  node={c}
                  selected={c.id === props.selectedConversationId}
                  onOpen={() => props.onOpenConversation(c.id)}
                />
              )}
            </For>
          </div>
        </section>

        <section data-group="initiatives">
          <GroupHeading title="Initiatives" />
          <Show
            when={props.tree.initiatives.length > 0}
            fallback={
              <Show
                when={props.loading}
                fallback={<p class="px-3 text-[11px] text-muted">No active initiatives.</p>}
              >
                <LoadingRows />
              </Show>
            }
          >
            <div class="@3xl:grid @3xl:grid-cols-2 @3xl:gap-2 @3xl:px-3 @6xl:grid-cols-3">
              <For
                each={
                  props.allInitiatives
                    ? props.tree.initiatives
                    : props.tree.initiatives.slice(0, props.initiativesShown)
                }
              >
                {i => <InitiativeRow node={i} tree={props} />}
              </For>
            </div>
            <Show when={props.tree.initiatives.length > props.initiativesShown}>
              <button
                type="button"
                class="mx-3 mt-1 text-[11px] text-brand hover:underline"
                data-testid="home-tree-initiatives-all"
                onClick={() => props.onToggleAllInitiatives()}
              >
                {props.allInitiatives
                  ? 'Show fewer'
                  : `Show all ${props.tree.initiatives.length} initiatives`}
              </button>
            </Show>
          </Show>
        </section>

        <Show when={props.tree.otherSessions.length > 0}>
          <section data-group="other-sessions">
            <GroupHeading title="Other sessions" />
            <div class="px-1">
              <For each={props.tree.otherSessions}>
                {s => <SessionRow node={s} depth={0} tree={props} />}
              </For>
            </div>
          </section>
        </Show>

        <Show when={props.tree.history.length > 0}>
          <section data-group="history">
            <button
              type="button"
              class="flex w-full items-center gap-1 px-3 pt-4 pb-1 text-left"
              aria-expanded={props.historyOpen}
              data-testid="home-tree-history"
              onClick={() => props.onToggleHistory()}
            >
              <span
                class={`text-[9px] text-muted transition-transform ${props.historyOpen ? 'rotate-90' : ''}`}
              >
                ▶
              </span>
              <span class="text-[10px] font-bold tracking-wider text-muted uppercase">
                History ({props.tree.history.length})
              </span>
            </button>
            <Show when={props.historyOpen}>
              <div class="px-1">
                <For each={props.tree.history}>
                  {s => <SessionRow node={s} depth={0} tree={props} />}
                </For>
              </div>
            </Show>
          </section>
        </Show>
      </div>
    </nav>
  );
}
