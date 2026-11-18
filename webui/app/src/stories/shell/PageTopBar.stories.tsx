/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shared page top bar (`PageTopBar`) and page status bar (`PageStatusBar`)
 * on their own: the task details page's configuration, and a minimal one for a
 * page that is not about one initiative (the home page's Manager
 * conversation), which leaves out the priority, the copy-branch and progress
 * buttons, share, open in IDE and the activity strip.
 *
 * The slots take ordinary components; these stories fill them with the same
 * components the task page uses, wired to local state.
 */

import { createSignal, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { SessionPriority } from '@agent-harbor/rest-client';
import {
  PageTopBar,
  TopBarIconButton,
  TopBarSearch,
} from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import {
  PageStatusBar,
  STATUS_BAR_CHIP_CLASS,
  StatusBarDivider,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { ActivityStrip } from '../../components/task-details/ActivityStrip';
import { PriorityLight } from '../../components/task-details/PriorityLight';
import { SessionBreadcrumbs } from '../../components/task-details/SessionBreadcrumbs';
import { TaskDetailsSidebarToggleButton } from '../../components/task-details/TaskDetailsShell';
import { HamburgerMenu } from '../../components/layout/HamburgerMenu';
import { getAppMenuSections } from '../../lib/nav-registry';
import type { PlatformCapabilities } from '../../contexts/PlatformContext';
import type { ActivityEvent } from '~/viewmodel/activity-strip-vm';
import { StorybookProviders } from '../MockProviders';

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

function Icon(props: { d: string }): JSX.Element {
  return (
    <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24" aria-hidden="true">
      <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d={props.d} />
    </svg>
  );
}
const SHARE_ICON =
  'M8.684 13.342C8.886 12.938 9 12.482 9 12c0-.482-.114-.938-.316-1.342m0 2.684a3 3 0 110-2.684m0 2.684l6.632 3.316m-6.632-6l6.632-3.316m0 0a3 3 0 105.367-2.684 3 3 0 00-5.367 2.684zm0 9.316a3 3 0 105.368 2.684 3 3 0 00-5.368-2.684z';
const IDE_ICON = 'M10 20l4-16m4 4l4 4-4 4M6 16l-4-4 4-4';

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

function Sides(props: { left: boolean; setLeft: (v: boolean) => void }): JSX.Element {
  return (
    <>
      <TaskDetailsSidebarToggleButton
        side="left"
        active={props.left}
        onClick={() => props.setLeft(!props.left)}
      />
      <HamburgerMenu sections={getAppMenuSections(CAPABILITIES)} isActive={() => false} />
    </>
  );
}

/** The task details page: priority, workspace › task, copy branch, progress, icons, strip. */
function TaskPageBar(): JSX.Element {
  const [left, setLeft] = createSignal(true);
  const [right, setRight] = createSignal(true);
  const [priority, setPriority] = createSignal<SessionPriority>('high');
  const [last, setLast] = createSignal('');
  return (
    <Frame note={last() || 'Hover the strip, press Ctrl+K, or click the icons.'}>
      <PageTopBar
        testId="story-top-bar"
        left={<Sides left={left()} setLeft={setLeft} />}
        crumbs={
          <>
            <PriorityLight
              priority={priority()}
              onChange={async level => {
                setPriority(level);
                return level;
              }}
            />
            <div class="min-w-0 flex-1">
              <SessionBreadcrumbs
                workspaceName="core"
                onWorkspaceClick={() => setLast('Workspace')}
                sessionPath={[
                  { id: 's1', name: 'Implement OAuth2 authentication', isActive: true },
                ]}
                onNavigate={id => setLast(`Navigate to ${id}`)}
                trailing={
                  <span class="ml-0.5 inline-flex h-6 items-center gap-1.5 px-1.5 font-mono text-[10px] text-muted">
                    <span class="h-1 w-12 overflow-hidden rounded-full bg-surface-hover">
                      <span class="block h-full w-2/5 rounded-full bg-brand/60" />
                    </span>
                    2/5
                  </span>
                }
              />
            </div>
          </>
        }
        actions={
          <>
            <TopBarSearch onOpen={() => setLast('Search opened')} />
            <TopBarIconButton label="Share this session" onClick={() => setLast('Share')}>
              <Icon d={SHARE_ICON} />
            </TopBarIconButton>
            <TopBarIconButton label="Open in IDE" onClick={() => setLast('Open in IDE')}>
              <Icon d={IDE_ICON} />
            </TopBarIconButton>
          </>
        }
        right={
          <TaskDetailsSidebarToggleButton
            side="right"
            active={right()}
            onClick={() => setRight(!right())}
          />
        }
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
              onLink={(link, event) => setLast(`${link.label}: ${event.label}`)}
              onCreateBranch={event => setLast(`Create Branch from ${event.label}`)}
            />
          </div>
        }
      />
    </Frame>
  );
}

/** A Manager conversation: no initiative in focus, so no priority, branch, share or strip. */
function ConversationBar(): JSX.Element {
  const [left, setLeft] = createSignal(true);
  const [right, setRight] = createSignal(false);
  const [last, setLast] = createSignal('');
  return (
    <Frame note={last() || 'The same bar with only the slots a conversation needs.'}>
      <PageTopBar
        testId="story-top-bar"
        left={<Sides left={left()} setLeft={setLeft} />}
        crumbs={
          <nav class="flex min-w-0 items-center gap-1 text-xs" aria-label="Breadcrumb">
            <span class="text-secondary">Home</span>
            <span class="text-muted">›</span>
            <span class="truncate font-medium text-brand">Manager · Plan the Q1 roadmap</span>
          </nav>
        }
        actions={<TopBarSearch onOpen={() => setLast('Search opened')} />}
        right={
          <TaskDetailsSidebarToggleButton
            side="right"
            active={right()}
            onClick={() => setRight(!right())}
            label="Toggle changes"
          />
        }
      />
    </Frame>
  );
}

/** The status bar the task page puts at the bottom. */
function StatusBar(): JSX.Element {
  return (
    <StorybookProviders>
      <div class="flex h-40 flex-col justify-end bg-surface-page">
        <PageStatusBar
          start={
            <>
              <span class={`${STATUS_BAR_CHIP_CLASS} bg-surface-hover`}>
                <span class="text-muted">Agent</span>
                <span class="text-primary">Claude Code</span>
              </span>
              <StatusBarDivider />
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
        />
      </div>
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

/** The task details page's configuration. */
export const TaskPage: Story = { render: () => <TaskPageBar /> };

/** A minimal configuration: a Manager conversation on the home page. */
export const Conversation: Story = { render: () => <ConversationBar /> };

/** The page status bar, with the chips the task page moves into it. */
export const StatusBarRow: Story = { name: 'Status bar', render: () => <StatusBar /> };
