/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task details page stories (specs/WebUI-Testing-Architecture.md, WTA-AREQ5).
 *
 * Every story renders the production `TaskDetailsPageView` driven by the
 * production `createTaskDetailsPageVM`, in the production `AppFrame`, over fake
 * services (`task-details-mock-services.ts`). A story declares no component and
 * no layout: a variant is a fixture (what the services answer) or an initial
 * ViewModel state. "StoryBook is supposed to mock only services used by the
 * ViewModels" (operator, 2026-11-05).
 *
 * The cards these stories used to hand-compose (harness, orchestration,
 * context files, the output inspector) have their own component stories
 * (`HarnessActivityCards`, `ContextFilesPanel`, `SessionGraph`, `SubSessionMenu`,
 * `OutputInspectionModal`); the page shows them through the events a fixture
 * replays.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { AppFrame } from '../../components/layout/AppFrame';
import { createTaskDetailsPageVM } from '../../pages/task-details/task-details-page-vm';
import type { TaskDetailsPageOptions } from '../../pages/task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../../pages/task-details/TaskDetailsPageView';
import { StorybookProviders } from '../MockProviders';
import { FakeInboxProvider } from '../fixtures/inbox';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
  type TaskDetailsFixture,
} from './task-details-mock-services';

const meta = {
  title: 'Pages/TaskDetails',
  component: TaskDetailsPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof TaskDetailsPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The page over a fixture, in the app frame. One place builds it, so every story is the same page. */
function page(fixture: TaskDetailsFixture, options: TaskDetailsPageOptions = {}) {
  return (
    <StorybookProviders>
      {/* The top bar's inbox (‹ Prev, bell, Next ›) and the priority light's level. */}
      <FakeInboxProvider>
        <AppFrame>
          <TaskDetailsPageView
            vm={createTaskDetailsPageVM(createMockTaskDetailsServices(fixture), options)}
          />
        </AppFrame>
      </FakeInboxProvider>
    </StorybookProviders>
  );
}

/** A task with a Manager, an implementation agent and two reviewers running (the live-agents pill). */
function manyAgentsFixture(): TaskDetailsFixture {
  const base = defaultTaskDetailsFixture();
  const session = (id: string, role: string, status: string) => ({
    id,
    role,
    status,
    started_at: '2026-01-26T10:22:00Z',
    prompt: base.session.prompt,
  });
  return {
    ...base,
    sessions: {
      task_id: base.taskId,
      total: 4,
      sessions: [
        session('mgr-1', 'manager', 'running'),
        session(base.session.id, 'implementation', 'running'),
        session('rev-sec', 'reviewer', 'running'),
        session('rev-perf', 'reviewer', 'running'),
      ],
    } as TaskDetailsFixture['sessions'],
  };
}

/** The task details page as the operator reviews it: header, left sidebar, activity, files. */
export const Default: Story = { render: () => page(defaultTaskDetailsFixture()) };

/** The left sidebar collapsed (the left sidebar toggle). */
export const LeftCollapsed: Story = {
  render: () => page(defaultTaskDetailsFixture(), { taskListVisible: false }),
};

/**
 * The left sidebar maximized (a double click, or Shift+Enter, on its top-bar
 * toggle; the same sidebar as the home page's): the groups reflow into cards.
 * The toggle's double click restores it; a click hides it.
 */
export const LeftWide: Story = {
  render: () => page(defaultTaskDetailsFixture(), { expanded: 'left' }),
};

/** The files panel collapsed (the right sidebar toggle). */
export const RightCollapsed: Story = {
  render: () => page(defaultTaskDetailsFixture(), { filesVisible: false }),
};

/** Both sidebars collapsed: the activity column alone. */
export const CenterOnly: Story = {
  render: () => page(defaultTaskDetailsFixture(), { taskListVisible: false, filesVisible: false }),
};

/** Several agents live: the pill, the Manager chevron and the session graph in the header. */
export const ManyAgents: Story = { render: () => page(manyAgentsFixture()) };

/** The same page at phone width: the header's two rows and the single-column layout. */
export const Narrow: Story = {
  render: () => page(manyAgentsFixture()),
  parameters: { viewport: { defaultViewport: 'mobile1' } },
  globals: { viewport: { value: 'mobile1' } },
};

/**
 * The right sidebar's Code category maximized (a double click, or Shift+Enter,
 * on the right sidebar toggle): the session's continuous diff with the file
 * list pinned beside it.
 */
export const CodeWide: Story = {
  render: () =>
    page(defaultTaskDetailsFixture(), {
      expanded: 'right',
      filesListPinned: true,
      reviewTab: 'code',
    }),
};

/** The Code category at the full width with the list unpinned: the diffs alone, side by side. */
export const CodeWideDiffOnly: Story = {
  render: () => page(defaultTaskDetailsFixture(), { expanded: 'right', reviewTab: 'code' }),
};

/**
 * The right sidebar opened on its AREQs category (RS-AREQ9): the proposals that
 * need the operator (approve, reword, reject work over the stand-in), the
 * branch's AREQ changes, and the undelivered inventory.
 */
export const ReviewAreqs: Story = {
  render: () => page(defaultTaskDetailsFixture(), { reviewTab: 'areqs' }),
};

/** Spec Changes: each spec file's summary and AREQs, the wide-blast-radius file, the diffs. */
export const ReviewSpecChanges: Story = {
  render: () => page(defaultTaskDetailsFixture(), { reviewTab: 'spec' }),
};

/** Tests: the plan's Verification entries per milestone, failing first, the added ones marked. */
export const ReviewTests: Story = {
  render: () => page(defaultTaskDetailsFixture(), { reviewTab: 'tests' }),
};

/** Implementation Details: each milestone's text as written and its Key Source Files. */
export const ReviewImplementationDetails: Story = {
  render: () => page(defaultTaskDetailsFixture(), { reviewTab: 'implementation' }),
};

/** Code: the session's diff (Load Full File, the pinned list) and the context files. */
export const ReviewCode: Story = {
  render: () => page(defaultTaskDetailsFixture(), { reviewTab: 'code' }),
};

/** The review sidebar at the full width on Tests: the milestones reflow into columns of cards. */
export const ReviewTestsWide: Story = {
  render: () => page(defaultTaskDetailsFixture(), { expanded: 'right', reviewTab: 'tests' }),
};
