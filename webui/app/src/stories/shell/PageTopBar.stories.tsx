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
import { expect, userEvent, within } from 'storybook/test';

import type { SessionPriority } from '@agent-harbor/rest-client';
import {
  PageTopBar,
  TopBarSearch,
} from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { LOCAL_CAPABILITIES } from '../../stand-ins/capabilities';
import { createStandInSearch } from '../../stand-ins/search';
import {
  PageStatusBar,
  STATUS_BAR_CHIP_CLASS,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { ActivityStrip } from '../../components/task-details/ActivityStrip';
import { ProgressDot } from '../../components/task-details/ProgressDot';
import { PriorityLight } from '../../components/task-details/PriorityLight';
import { OpenInIdeButton } from '../../components/task-details/OpenInIdeButton';
import {
  ActiveAgentsPill,
  SessionBreadcrumbs,
} from '../../components/task-details/SessionBreadcrumbs';
import type { ActiveAgent } from '../../components/task-details/agent-roles';
import { TaskDetailsSidebarToggleButton } from '../../components/task-details/TaskDetailsShell';
import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { getAppMenuSections } from '../../lib/nav-registry';
import type { ActivityEvent } from '~/viewmodel/activity-strip-vm';
import { StorybookProviders } from '../MockProviders';
import { AppFrame } from '../../components/layout/AppFrame';
import { FakeInboxProvider, storyInboxItems } from '../../stand-ins/inbox';
import { StatusBarInbox } from '../../components/common/InboxNavigation';
import {
  PageTitleCrumbs,
  PageWorkspaceSwitcher,
} from '../../components/layout/PageWorkspaceSwitcher';
import { createFakeWorkspaceSwitcher } from '../../stand-ins/workspaces';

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

/** A 24 px icon of the crumbs, as share. */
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
      <div class="flex h-[max(40rem,100vh)] flex-col bg-surface-page">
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
      <HamburgerMenu sections={getAppMenuSections(LOCAL_CAPABILITIES)} isActive={() => false} />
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
              {/* Title › pie › priority, as on the task page (TOP-63). */}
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
              <button
                type="button"
                class="inline-flex h-6 w-6 flex-none items-center justify-center rounded transition-colors hover:bg-surface-hover"
                aria-label="9 of 17 deliverables · 2 of 5 milestones. Open the milestones and sessions"
                title="9 of 17 deliverables · 2 of 5 milestones — milestones and sessions"
                onClick={() => setLast('Milestones and sessions')}
              >
                <ProgressDot tone="running" fraction={9 / 17} size={10} />
              </button>
              <PriorityLight
                compact
                priority={priority()}
                onChange={async level => {
                  setPriority(level);
                  return level;
                }}
              />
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
              <OpenInIdeButton
                variant="icon"
                small
                controlId="story-open-ide-preference-top-bar"
                taskId="task-story"
                platformMode="local"
                autoLoadPreference={false}
                openExternal={() => setLast('IDE')}
              />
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
        crumbs={<PageTitleCrumbs services={workspaces} title="Plan the Q1 roadmap" />}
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
 * The status bar the task page puts at the bottom: ONE row in the app frame's
 * footer. At the left the global group: the bell, `⌥] Next in inbox`,
 * `⌘N New conversation`, `⌘? All shortcuts`, then the session's chips;
 * right-aligned the hints of the focused element. Every shortcut is a button.
 * Narrow the window: the chips go first, then the hints, then New
 * conversation, then All shortcuts; the bell and Next stay.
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
            // The inbox, at the bar's left edge (the operator, 2026-11-19):
            // the bell with its count and "⌥] Next in inbox", over the
            // stand-in inbox; the bell's list opens upward.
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

/** Nothing waits: the bell without a number, Next in inbox disabled. */
export const StatusBarNoInput: Story = {
  name: 'Status bar, no input needed',
  render: () => <StatusBar items={0} />,
};

/** One item waits: the bell with 1, Next in inbox leads to it. */
export const StatusBarOneItem: Story = {
  name: 'Status bar, one item',
  render: () => <StatusBar items={1} />,
};

/** Twelve items wait: the two-digit number stays inside the bell's button. */
export const StatusBarTwelveItems: Story = {
  name: 'Status bar, twelve items',
  render: () => <StatusBar items={12} />,
};

// Popups open (the design review's `popups` group, specs/Design-System/WebUI/top-bar.md):
// each story opens one popup by clicking (or hovering) its real trigger in a
// play function and waits until it shows. The frame is at least 40rem tall so they fit.

/** A play function: activate the element with test id `trigger`, then wait for `popup` to show. */
function openPopup(
  trigger: string,
  popup: (screen: ReturnType<typeof within>) => Promise<HTMLElement>,
  how: 'click' | 'hover' | 'focus' = 'click',
) {
  return async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const target = await within(canvasElement).findByTestId(trigger);
    // A tick of the strip opens its popup on focus (keyboard) or under the real pointer.
    if (how === 'focus') target.focus();
    else if (how === 'hover') await userEvent.hover(target);
    else await userEvent.click(target);
    await expect(await popup(within(canvasElement.ownerDocument.body))).toBeVisible();
  };
}

/**
 * The hamburger menu open, its "Theme ▸" submenu too (TOP-64): beside the
 * panel, every theme with its live preview, in two columns.
 */
async function openThemeMenu({ canvasElement }: { canvasElement: HTMLElement }) {
  const canvas = within(canvasElement);
  await userEvent.click(await canvas.findByTestId('nav-hamburger-menu'));
  await userEvent.click(await canvas.findByTestId('nav-menu-theme'));
  await expect(await canvas.findByRole('menu', { name: 'Theme' })).toBeVisible();
}

/** The hamburger menu and its theme submenu open, beside the panel. */
export const HamburgerOpen: Story = {
  render: () => <TaskPageBar />,
  play: openThemeMenu,
};

/** The same in the light theme: each preview keeps its own theme. */
export const HamburgerOpenLight: Story = {
  render: () => <TaskPageBar />,
  globals: { theme: 'light' },
  play: openThemeMenu,
};

/** At phone width the submenu does not fit beside the panel: it opens in place, one column. */
export const HamburgerOpenNarrow: Story = {
  render: () => <TaskPageBar />,
  parameters: { viewport: { defaultViewport: 'mobile1' } },
  globals: { viewport: { value: 'mobile1' } },
  play: openThemeMenu,
};

/** The narrow fallback in the light theme. */
export const HamburgerOpenNarrowLight: Story = {
  render: () => <TaskPageBar />,
  parameters: { viewport: { defaultViewport: 'mobile1' } },
  globals: { viewport: { value: 'mobile1' }, theme: 'light' },
  play: openThemeMenu,
};

/** The priority light's menu open. */
export const PriorityMenuOpen: Story = {
  render: () => <TaskPageBar />,
  play: openPopup('priority-light', s => s.findByTestId('priority-light-menu')),
};

/** The workspace switcher open, in the bar. */
export const WorkspaceSwitcherOpen: Story = {
  render: () => <TaskPageBar />,
  play: openPopup('workspace-switcher-trigger', s =>
    s.findByRole('dialog', { name: 'Select workspace' }),
  ),
};

/** The strip's popup over a commit tick (focused): its diff link. */
export const StripPopupCommit: Story = {
  render: () => <TaskPageBar />,
  play: openPopup('activity-strip-marker-c1', s => s.findByTestId('activity-strip-popup'), 'focus'),
};

/** The strip's popup over a moment tick (focused): seek and Create Branch. */
export const StripPopupMoment: Story = {
  render: () => <TaskPageBar />,
  play: openPopup('activity-strip-marker-m1', s => s.findByTestId('activity-strip-popup'), 'focus'),
};

/** The status bar's bell pressed: the inbox list opens upward. */
export const StatusBarInboxOpen: Story = {
  name: 'Status bar, inbox open',
  render: () => <StatusBar />,
  play: openPopup('input-required-trigger', s => s.findByTestId('inbox-list')),
};

/** All shortcuts pressed: the shortcut help dialog. */
export const StatusBarAllShortcutsOpen: Story = {
  name: 'Status bar, all shortcuts open',
  render: () => <StatusBar />,
  play: openPopup('shortcut-all-shortcuts', s => s.findByTestId('shortcut-help')),
};
