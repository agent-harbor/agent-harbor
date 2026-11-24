/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Plan page stories (WTA-AREQ5): the production PlanPageView over
 * createPlanPageVM, in the app frame. The stand-in task creation answers with
 * a session (submitting stays in the story) or refuses, as a story chooses.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';

import { PlanPageView } from '../../pages/plan/PlanPageView';
import { createPlanPageVM, type PlanPageServices } from '../../pages/plan/plan-page-vm';
import { standInServices } from '../../stand-ins';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';

function page(createTask: PlanPageServices['createTask']) {
  const vm = createPlanPageVM(standInServices({ createTask, navigate: () => undefined }));
  return (
    <StorybookProviders>
      <AppPageFrame title="Plan">
        <PlanPageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const created: PlanPageServices['createTask'] = async () =>
  ({ task_id: 'task-plan-1', session_ids: ['sess-plan-1'] }) as Awaited<
    ReturnType<PlanPageServices['createTask']>
  >;

const meta = {
  title: 'Pages/Plan',
  component: PlanPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof PlanPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The form as it opens: the editor template in the goal, automatic iterations. */
export const Default: Story = { render: () => page(created) };

/** The server refuses the task: the form says why and keeps what was typed. */
export const SubmitFails: Story = {
  render: () =>
    page(async () => {
      throw new Error('The daemon is not reachable');
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const goal = (await canvas.findByLabelText('Goal')) as HTMLTextAreaElement;
    // Replace the editor template (an emptied goal gets the template back).
    await userEvent.type(goal, 'Add rate limiting to the REST API', {
      initialSelectionStart: 0,
      initialSelectionEnd: goal.value.length,
    });
    await userEvent.click(await canvas.findByTestId('plan-submit-button'));
    await canvas.findByText(/not reachable/);
  },
};
