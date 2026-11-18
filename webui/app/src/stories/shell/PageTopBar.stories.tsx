/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shared page top bar (`PageTopBar`) and page status bar (`PageStatusBar`)
 * on their own: the task details page's configuration, and a minimal one for a
 * page that is not about one initiative (the home page's Manager
 * conversation), which leaves out the priority, the copy-branch and progress
 * buttons, share, open in IDE and the activity strip. Both lead their crumbs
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
import {
  PageStatusBar,
  STATUS_BAR_CHIP_CLASS,
  StatusBarDivider,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { ActivityStrip } from '../../components/task-details/ActivityStrip';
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
import { FakeInboxProvider } from '../fixtures/inbox';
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
const COPY_ICON =
  'M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z';

/** A 24 px icon of the crumbs, as the copy-branch button. */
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
 * The task details page: the workspace switcher › task, then copy branch, share,
 * IDE and priority as small icons, the progress; search on the right; the strip.
 */
function TaskPageBar(props: { edgePlacement?: 'top' | 'bottom'; agents?: number }): JSX.Element {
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
            <div class="min-w-0 flex-1">
              <SessionBreadcrumbs
                sessionPath={[
                  { id: 's1', name: 'Implement OAuth2 authentication', isActive: true },
                ]}
                onNavigate={id => setLast(`Navigate to ${id}`)}
                trailing={
                  <>
                    <CrumbIcon label="Copy branch" d={COPY_ICON} onClick={() => setLast('Copy')} />
                    <CrumbIcon
                      label="Share this session"
                      d={SHARE_ICON}
                      onClick={() => setLast('Share')}
                    />
                    <CrumbIcon label="Open in IDE" d={IDE_ICON} onClick={() => setLast('IDE')} />
                    <PriorityLight
                      compact
                      priority={priority()}
                      onChange={async level => {
                        setPriority(level);
                        return level;
                      }}
                    />
                    <span class="ml-0.5 inline-flex h-6 items-center gap-1.5 px-1.5 font-mono text-[10px] text-muted">
                      <span class="h-1 w-12 overflow-hidden rounded-full bg-surface-hover">
                        <span class="block h-full w-2/5 rounded-full bg-brand/60" />
                      </span>
                      2/5
                    </span>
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
                  </>
                }
              />
            </div>
          </>
        }
        actions={
          <>
            <TopBarSearch onOpen={() => setLast('Search opened')} />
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
        actions={<TopBarSearch onOpen={() => setLast('Search opened')} />}
        right={
          <TaskDetailsSidebarToggleButton {...sidebars.toggle('right')} label="Toggle changes" />
        }
      />
    </Frame>
  );
}

/** The status bar the task page puts at the bottom: one line, informational only. */
function StatusBar(): JSX.Element {
  return (
    <StorybookProviders>
      <FakeInboxProvider>
        <div class="flex h-[30rem] flex-col justify-end bg-surface-page">
          <PageStatusBar
            start={
              <>
                <span class={STATUS_BAR_CHIP_CLASS}>warm · 4 min left</span>
              </>
            }
            end={
              <>
                <span class={STATUS_BAR_CHIP_CLASS}>⛨ 2 halts prevented</span>
                <span class={STATUS_BAR_CHIP_CLASS}>◳ 14 snapshots · 3.2 MB</span>
                <StatusBarDivider />
                <span class={STATUS_BAR_CHIP_CLASS}>$0.61 · $2.49/h</span>
                <span class={STATUS_BAR_CHIP_CLASS}>ctx 3%</span>
              </>
            }
            // The inbox's ‹ Prev, bell and Next › at the right end, over the
            // stand-in inbox: the bell's list opens upward.
            trailing={<StatusBarInbox />}
          />
        </div>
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

/** A minimal configuration: a Manager conversation on the home page. */
export const Conversation: Story = { render: () => <ConversationBar /> };

/** The page status bar, with the chips the task page moves into it. */
export const StatusBarRow: Story = { name: 'Status bar', render: () => <StatusBar /> };
