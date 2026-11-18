/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's left tree (specs/WebUI-PRD.md, WHOME-AREQ2 and WHOME-AREQ3):
 * Manager conversations, initiatives with a progress bar per campaign, their
 * sessions and sub-sessions, Other sessions and a collapsed History. The
 * header's full-screen button opens the dashboard. Renders only what it is
 * given; every click is a callback.
 */

import { For, Show, type JSX } from 'solid-js';

import { MilestoneProgressBar } from '../task-details/MilestoneProgress';
import { TaskListItem } from '../task-details/TaskListItem';
import { campaignAsMilestoneProgress, taskListStatus } from '../../pages/home/home-tree';
import type {
  CampaignNode,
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

const STATUS_DOT: Record<string, string> = {
  running: 'bg-green-400',
  provisioning: 'bg-green-400/60',
  queued: 'bg-zinc-400',
  paused: 'bg-yellow-400',
  pausing: 'bg-yellow-400',
  waiting: 'bg-yellow-400',
  failed: 'bg-red-400',
  stalled: 'bg-red-400',
  completed: 'bg-sky-400',
  finished: 'bg-sky-400',
  planned: 'bg-zinc-500',
};

const dot = (status: string) => STATUS_DOT[status] ?? 'bg-zinc-500';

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

/** A campaign's progress: the task page's `MilestoneProgressBar`, under its name when it has one. */
function CampaignProgress(props: { campaign: CampaignNode; named: boolean }) {
  return (
    <div
      data-testid="campaign-progress"
      title={`${props.campaign.title}: ${props.campaign.completed}/${props.campaign.total} milestones, ${props.campaign.state}${
        props.campaign.currentMilestone ? ` — ${props.campaign.currentMilestone}` : ''
      }`}
    >
      <Show when={props.named}>
        <span class="block truncate text-[10px] text-secondary">{props.campaign.title}</span>
      </Show>
      <MilestoneProgressBar data={campaignAsMilestoneProgress(props.campaign)} />
    </div>
  );
}

function InitiativeRow(props: { node: InitiativeNode; tree: HomeTreeProps }) {
  const open = () => props.tree.isExpanded(props.node.id);
  return (
    <div data-node="initiative" data-id={props.node.id} class="px-1">
      <div class="flex items-center gap-1.5 rounded-md px-2 pt-1.5 text-xs text-heading">
        <Toggle
          open={open()}
          onClick={() => props.tree.onToggle(props.node.id)}
          label={`Campaigns of ${props.node.title}`}
        />
        <span class="truncate font-semibold" title={props.node.title}>
          {props.node.title}
        </span>
        <Show when={props.node.undeliveredAreqs > 0}>
          <span
            class="shrink-0 text-[9px] text-muted"
            title="Approved AREQs of this initiative not shipped yet"
            data-testid="initiative-undelivered"
          >
            {props.node.undeliveredAreqs} undelivered
          </span>
        </Show>
        <Badge count={props.node.inbox} label="Sessions waiting on you" />
      </div>
      <div class="space-y-1 pt-1 pr-2 pb-1.5 pl-7">
        <For each={props.node.campaigns}>
          {c => (
            // A lone plan is its own initiative: its title is already the row's.
            <CampaignProgress
              campaign={c}
              named={props.node.campaigns.length > 1 || c.title !== props.node.title}
            />
          )}
        </For>
      </div>
      <Show when={open()}>
        <For each={props.node.campaigns}>
          {campaign => {
            const key = `${props.node.id}/${campaign.id}`;
            return (
              <div data-node="campaign" data-id={campaign.id}>
                <div class="flex items-center gap-1.5 py-1 pr-3 pl-6 text-xs text-secondary">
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
                  <span
                    class={`h-1.5 w-1.5 shrink-0 rounded-full ${dot(campaign.state)}`}
                    title={campaign.state}
                  />
                  <span class="truncate" title={campaign.planPath}>
                    {campaign.title}
                  </span>
                  <span class="ml-auto shrink-0 text-[9px] text-muted">{campaign.state}</span>
                </div>
                <Show when={props.tree.isExpanded(key)}>
                  <For each={campaign.sessions}>
                    {s => <SessionRow node={s} depth={2} tree={props.tree} />}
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
          <div class="px-1">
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
            <For
              each={
                props.allInitiatives
                  ? props.tree.initiatives
                  : props.tree.initiatives.slice(0, props.initiativesShown)
              }
            >
              {i => <InitiativeRow node={i} tree={props} />}
            </For>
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
