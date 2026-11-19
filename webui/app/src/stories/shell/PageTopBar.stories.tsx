/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shared page top bar (`PageTopBar`) and page status bar (`PageStatusBar`)
 * on their own: the task details page's configuration, and a minimal one for a
 * page that is not about one initiative (the home page's Manager
 * conversation), which leaves out the progress ring, the priority, share,
 * open in IDE and the activity strip. Both lead their crumbs
 * with the workspace switcher.
 *
 * The slots take ordinary components; these stories fill them with the same
 * components the task page uses, wired to local state.
 */

import { createSignal, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { SessionPriority } from '@agent-harbor/rest-client';
import {
  PageTopBar,
  TopBarSearch,
} from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { createStandInSearch } from '../fixtures/search';
import {
  PageStatusBar,
  STATUS_BAR_CHIP_CLASS,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { ActivityStrip } from '../../components/task-details/ActivityStrip';
import { ProgressDot } from '../../components/task-details/ProgressDot';
import { PriorityLight } from '../../components/task-details/PriorityLight';
import {
  ActiveAgentsPill,
  SessionBreadcrumbs,
} from '../../components/task-details/SessionBreadcrumbs';
import type { ActiveAgent } from '../../components/task-details/agent-roles';
import { TaskDetailsSidebarToggleButton } from '../../components/task-details/TaskDetailsShell';
import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { getAppMenuSections } from '../../lib/nav-registry';
import type { PlatformCapabilities } from '../../contexts/PlatformContext';
import type { ActivityEvent } from '~/viewmodel/activity-strip-vm';
import { StorybookProviders } from '../MockProviders';
import { AppFrame } from '../../components/layout/AppFrame';
import { FakeInboxProvider, storyInboxItems } from '../fixtures/inbox';
import { StatusBarInbox } from '../../components/common/InboxNavigation';
import { PageWorkspaceSwitcher } from '../../components/layout/PageWorkspaceSwitcher';
import { createFakeWorkspaceSwitcher } from '../fixtures/workspaces';

const CAPABILITIES: PlatformCapabilities = {
  mode: 'local',
  auth: false,
  billing: false,
  teams: false,
  managedExecutors: false,
  pdfExport: false,
};

const MIN = 60_000;
const NOW = Date.parse('2026-11-18T12:00:00Z');
const at = (minutesAgo: number) => NOW - minutesAgo * MIN;
const events: ActivityEvent[] = [
  { id: 'start', kind: 'session_started', tMs: at(95), label: 'Session started' },
  { id: 'c1', kind: 'commit', tMs: at(78), label: 'Commit 3f9a2c1', commitId: '3f9a2c1' },
  { id: 'q', kind: 'question', tMs: at(64), label: 'Which token store?', questionId: 'q' },
  {
    id: 'm1',
    kind: 'moment',
    tMs: at(41),
    label: 'Before the rewrite',
    momentId: 'm1',
    snapshotId: 's1',
  },
  {
    id: 'cp',
    kind: 'compaction',
    tMs: at(30),
    label: 'Conversation compacted',
    compactionId: 'cp',
  },
  { id: 'c2', kind: 'commit', tMs: at(12), label: 'Commit 9b07d4e', commitId: '9b07d4e' },
];

function Icon(props: { d: string; small?: boolean }): JSX.Element {
  return (
    <svg
      class={props.small ? 'h-3.5 w-3.5' : 'h-4 w-4'}
      fill="none"
      stroke="currentColor"
      viewBox="0 0 24 24"
      aria-hidden="true"
    >
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d={props.d} />
    </svg>
  );
}
const SHARE_ICON =
  'M8.684 13.342C8.886 12.938 9 12.482 9 12c0-.482-.114-.938-.316-1.342m0 2.684a3 3 0 110-2.684m0 2.684l6.632 3.316m-6.632-6l6.632-3.316m0 0a3 3 0 105.367-2.684 3 3 0 00-5.367 2.684zm0 9.316a3 3 0 105.368 2.684 3 3 0 00-5.368-2.684z';
const IDE_ICON = 'M10 20l4-16m4 4l4 4-4 4M6 16l-4-4 4-4';

/** A 24 px icon of the crumbs, as share and open in IDE. */
function CrumbIcon(props: { label: string; d: string; onClick: () => void }): JSX.Element {
  return (
    <button
      type="button"
      class="inline-flex h-6 w-6 flex-none items-center justify-center rounded text-muted transition-colors hover:bg-surface-hover hover:text-primary"
      title={props.label}
      aria-label={props.label}
      onClick={() => props.onClick()}
    >
      <Icon d={props.d} small />
    </button>
  );
}

/** The stand-in's live agents, the first `n` of which a story shows. */
const LIVE_AGENTS: ActiveAgent[] = [
  { id: 'impl-1', role: 'implementation', label: 'Implement OAuth2', status: 'running' },
  { id: 'mgr-1', role: 'manager', label: 'Manager', status: 'running' },
  { id: 'rev-sec', role: 'reviewer', label: 'Security review', status: 'running' },
  { id: 'rev-perf', role: 'reviewer', label: 'Performance review', status: 'paused' },
  { id: 'research-1', role: 'research', label: 'Token research', status: 'running' },
  { id: 'plan-1', role: 'planning', label: 'Rollout plan', status: 'running' },
];

function Frame(props: { children: JSX.Element; note: string }): JSX.Element {
  return (
    <StorybookProviders>
      <div class="flex h-[22rem] flex-col bg-surface-page">
        {props.children}
        <p class="flex-1 p-4 text-xs text-muted">{props.note}</p>
      </div>
    </StorybookProviders>
  );
}

/**
 * The two sidebars' state behind the toggles, as the pages keep it: each one's
 * visibility, and the one maximized (a toggle's double click or Shift+Enter).
 */
function createSidebars(initial: { left: boolean; right: boolean }) {
  const [left, setLeft] = createSignal(initial.left);
  const [right, setRight] = createSignal(initial.right);
  const [maximized, setMaximized] = createSignal<'left' | 'right' | null>(null);
  const toggle = (side: 'left' | 'right') => ({
    side,
    active: side === 'left' ? left() : right(),
    onClick: () => (side === 'left' ? setLeft(v => !v) : setRight(v => !v)),
    maximized: maximized() === side,
    otherMaximized: maximized() !== null && maximized() !== side,
    onMaximizedChange: (next: boolean) => setMaximized(next ? side : null),
  });
  const describe = () =>
    `Left ${left() ? 'shown' : 'hidden'}, right ${right() ? 'shown' : 'hidden'}` +
    (maximized() ? `; the ${maximized()} sidebar maximized.` : '.');
  return { toggle, describe };
}

type Sidebars = ReturnType<typeof createSidebars>;

function Sides(props: { sidebars: Sidebars }): JSX.Element {
  return (
    <>
      <TaskDetailsSidebarToggleButton {...props.sidebars.toggle('left')} />
      <HamburgerMenu sections={getAppMenuSections(CAPABILITIES)} isActive={() => false} />
    </>
  );
}

/**
 * The task details page: the workspace switcher › progress ring › priority ›
 * title (its ▾ lists the task's sessions), the live agents, a divider, share
 * and IDE as small icons; search on the right; the strip.
 */
function TaskPageBar(props: {
  edgePlacement?: 'top' | 'bottom';
  agents?: number;
  /** A query typed into the search, its completions open. */
  searchQuery?: string;
  /** The search service fails with this message. */
  searchFails?: string;
}): JSX.Element {
  const [focused, setFocused] = createSignal<string>(LIVE_AGENTS[0]!.id);
  const [managerOpen, setManagerOpen] = createSignal(false);
  const sidebars = createSidebars({ left: true, right: true });
  const [priority, setPriority] = createSignal<SessionPriority>('high');
  const [last, setLast] = createSignal('');
  const workspaces = createFakeWorkspaceSwitcher();
  return (
    <Frame
      note={`${last() || 'Hover the strip, press Ctrl+K, or click the icons; double-click a sidebar toggle to maximize it.'} ${sidebars.describe()}`}
    >
      <PageTopBar
        testId="story-top-bar"
        {...(props.edgePlacement ? { edgePlacement: props.edgePlacement } : {})}
        left={<Sides sidebars={sidebars} />}
        crumbs={
          <>
            <PageWorkspaceSwitcher services={workspaces} separator />
            <div class="flex min-w-0 flex-1 items-center gap-1">
              <button
                type="button"
                class="inline-flex h-6 w-6 flex-none items-center justify-center rounded transition-colors hover:bg-surface-hover"
                aria-label="2 of 5 milestones. Open the milestones and sessions"
                onClick={() => setLast('Milestones and sessions')}
              >
                <ProgressDot tone="running" fraction={0.4} size={10} />
              </button>
              <PriorityLight
                compact
                priority={priority()}
                onChange={async level => {
                  setPriority(level);
                  return level;
                }}
              />
              <div class="min-w-0">
                <SessionBreadcrumbs
                  sessionPath={[
                    {
                      id: 's1',
                      name: 'Implement OAuth2 authentication with refresh-token rotation and revocation',
                      isActive: true,
                    },
                  ]}
                  sessions={[
                    {
                      id: 's1',
                      name: 'Implement OAuth2',
                      parentIds: [],
                      depth: 0,
                      role: 'implementation',
                      status: 'running',
                    },
                    {
                      id: 'mgr',
                      name: 'Manager',
                      parentIds: [],
                      depth: 0,
                      role: 'manager',
                      status: 'running',
                    },
                  ]}
                  currentSessionId="s1"
                  onNavigate={id => setLast(`Navigate to ${id}`)}
                />
              </div>
              <ActiveAgentsPill
                agents={LIVE_AGENTS.slice(0, props.agents ?? 2)}
                focusedAgentId={focused()}
                onFocusAgent={id => {
                  setFocused(id);
                  setLast(`Message target: ${id}`);
                }}
                isManagerPopupOpen={managerOpen()}
                onToggleManagerPopup={() => setManagerOpen(v => !v)}
                onCloseManagerPopup={() => setManagerOpen(false)}
                renderManagerPopup={() => (
                  <p class="p-3 text-xs text-muted">The Manager's popup (a stand-in).</p>
                )}
              />
              <span class="mx-0.5 h-4 w-px flex-none bg-bdr" aria-hidden="true" />
              <CrumbIcon
                label="Share this session"
                d={SHARE_ICON}
                onClick={() => setLast('Share')}
              />
              <CrumbIcon label="Open in IDE" d={IDE_ICON} onClick={() => setLast('IDE')} />
            </div>
          </>
        }
        actions={
          <>
            <TopBarSearch
              complete={createStandInSearch(
                props.searchFails ? { failing: props.searchFails } : {},
              )}
              onSelect={completion => setLast(`Opened ${completion.title}`)}
              {...(props.searchQuery ? { initialQuery: props.searchQuery } : {})}
            />
          </>
        }
        right={<TaskDetailsSidebarToggleButton {...sidebars.toggle('right')} />}
        edge={
          <div class="px-3">
            <ActivityStrip
              startMs={at(95)}
              endMs={NOW}
              idleSpans={[
                {
                  startMs: at(64),
                  endMs: at(52),
                  reason: 'feedback',
                  label: 'waiting for your answer',
                  approximate: true,
                },
              ]}
              events={events}
              nowMs={NOW}
              live
              placement="below"
              onLink={(link, event) => setLast(`${link.label}: ${event.label}`)}
              onCreateBranch={event => setLast(`Fork here from ${event.label}`)}
            />
          </div>
        }
      />
    </Frame>
  );
}

/** A Manager conversation: no initiative in focus, so no priority, branch, share or strip. */
function ConversationBar(): JSX.Element {
  const sidebars = createSidebars({ left: true, right: false });
  const [last, setLast] = createSignal('');
  const workspaces = createFakeWorkspaceSwitcher();
  return (
    <Frame
      note={`${last() || 'The same bar with only the slots a conversation needs.'} ${sidebars.describe()}`}
    >
      <PageTopBar
        testId="story-top-bar"
        left={<Sides sidebars={sidebars} />}
        crumbs={
          <nav class="flex min-w-0 items-center gap-1 text-xs" aria-label="Breadcrumb">
            <PageWorkspaceSwitcher services={workspaces} separator />
            <span class="truncate font-medium text-brand">Manager · Plan the Q1 roadmap</span>
          </nav>
        }
        actions={
          <TopBarSearch
            complete={createStandInSearch()}
            onSelect={completion => setLast(`Opened ${completion.title}`)}
          />
        }
        right={
          <TaskDetailsSidebarToggleButton {...sidebars.toggle('right')} label="Toggle changes" />
        }
      />
    </Frame>
  );
}

/**
 * The status bar the task page puts at the bottom: ONE row of three groups in
 * the app frame's footer: the New conversation hint and the session's chips at
 * the left, the shortcuts in the middle, and the inbox (with its Alt+[ / Alt+]
 * shortcuts) at the right. Narrow the window: the
 * chips go first, then the shortcuts, then the hint; the inbox stays.
 */
function StatusBar(props: { items?: number }): JSX.Element {
  return (
    <StorybookProviders>
      <FakeInboxProvider
        {...(props.items === undefined ? {} : { items: storyInboxItems(props.items) })}
      >
        <AppFrame>
          <PageStatusBar
            start={
              <>
                <span class={STATUS_BAR_CHIP_CLASS}>warm · 4 min left</span>
              </>
            }
            // The right group is the inbox's alone (the operator, 2026-11-19):
            // "Your input needed: [bell N] [Prev] [Next]" with Alt+[ and Alt+],
            // over the stand-in inbox; the bell's list opens upward. The
            // changes recorded are the instructions card's.
            trailing={<StatusBarInbox />}
          />
        </AppFrame>
      </FakeInboxProvider>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Shell/Top bar',
  component: PageTopBar,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof PageTopBar>;

export default meta;
type Story = StoryObj<typeof meta>;

/**
 * The task details page's configuration: the activity strip flush with the top
 * edge (the default), its popup opening downward over the bar.
 */
export const TaskPage: Story = { render: () => <TaskPageBar /> };

/** Six live agents in the pill: three avatars, "+2" and the Manager's chevron. */
export const TaskPageSixAgents: Story = { render: () => <TaskPageBar agents={6} /> };

/** The strip back under the row (`edgePlacement="bottom"`), the earlier layout. */
export const TaskPageStripBelow: Story = {
  render: () => <TaskPageBar edgePlacement="bottom" />,
};

/**
 * The search with "auth" typed in: its completions drop down under the box
 * (the stand-in search service). Arrows move, Enter opens, Escape closes.
 */
export const SearchCompletions: Story = {
  render: () => <TaskPageBar searchQuery="auth" />,
};

/** The search service failing: the dropdown says why. */
export const SearchFails: Story = {
  render: () => <TaskPageBar searchQuery="auth" searchFails="the index is rebuilding" />,
};

/** A minimal configuration: a Manager conversation on the home page. */
export const Conversation: Story = { render: () => <ConversationBar /> };

/** The page status bar, with the chips the task page moves into it. */
export const StatusBarRow: Story = { name: 'Status bar', render: () => <StatusBar /> };

/** Nothing waits: "No input needed", the bell without a number, Prev and Next disabled. */
export const StatusBarNoInput: Story = {
  name: 'Status bar, no input needed',
  render: () => <StatusBar items={0} />,
};

/** One item waits: "Your input needed:", the bell with 1. */
export const StatusBarOneItem: Story = {
  name: 'Status bar, one item',
  render: () => <StatusBar items={1} />,
};

/** Twelve items wait: the two-digit number stays inside the bell's button. */
export const StatusBarTwelveItems: Story = {
  name: 'Status bar, twelve items',
  render: () => <StatusBar items={12} />,
};
