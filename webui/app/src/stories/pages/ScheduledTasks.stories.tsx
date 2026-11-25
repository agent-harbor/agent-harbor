/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Scheduled Tasks page stories (WTA-AREQ5): the production list and task
 * page Views over their page ViewModels and the stand-in scheduled-task
 * client (`stand-ins/scheduled-tasks.ts`), in the app frame.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { ScheduledTaskPageView } from '../../pages/scheduled-tasks/ScheduledTaskPageView';
import { ScheduledTasksPageView } from '../../pages/scheduled-tasks/ScheduledTasksPageView';
import {
  createScheduledTaskPageVM,
  createScheduledTasksPageVM,
} from '../../pages/scheduled-tasks/scheduled-tasks-page-vm';
import { standInServices } from '../../stand-ins';
import {
  createStandInScheduledTasksClient,
  type StandInScheduledTasksOptions,
} from '../../stand-ins/scheduled-tasks';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';

function services(options: StandInScheduledTasksOptions = {}) {
  return standInServices({ client: createStandInScheduledTasksClient(options) });
}

function listPage(options: StandInScheduledTasksOptions = {}) {
  const vm = createScheduledTasksPageVM(services(options), { openDetail: () => undefined });
  return (
    <StorybookProviders>
      <AppPageFrame title="Scheduled Tasks">
        <ScheduledTasksPageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

function taskPage(taskId: string) {
  const vm = createScheduledTaskPageVM(services(), { taskId: () => taskId });
  return (
    <StorybookProviders>
      <AppPageFrame title="Scheduled Task">
        <ScheduledTaskPageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Scheduled Tasks',
  component: ScheduledTasksPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof ScheduledTasksPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The tenant's tasks: a manual nightly task, a paused one, a practice-owned one. */
export const List: Story = { render: () => listPage() };

/** The tenant holds no scheduled tasks. */
export const Empty: Story = { render: () => listPage({ tasks: [] }) };

/** The server cannot be reached: the list says why. */
export const Unreachable: Story = {
  render: () => listPage({ failWith: 'The daemon is not reachable' }),
};

/** Deleting the practice-owned task is refused; the list shows the server's reason. */
export const ManagedDeleteRefused: Story = {
  render: () => listPage(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('delete-button-st-practice-check'));
    await expect(await canvas.findByTestId('scheduled-tasks-error')).toHaveTextContent(
      /managed by practice Release checks/,
    );
  },
};

/** One task: its configuration and run history. */
export const Task: Story = { render: () => taskPage('st-nightly-deps') };

/** A practice-owned task: the fields its practice controls are marked. */
export const ManagedTask: Story = { render: () => taskPage('st-practice-check') };
