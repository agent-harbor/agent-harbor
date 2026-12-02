/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for LaunchOptionsModal component.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';
import {
  LaunchOptionsModal,
  type LaunchOptions,
  type LaunchExtensionOption,
} from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';
import { SchedulingVM } from '@agent-harbor/webui-shared/viewmodel/scheduling-vm';
import { createFixtureLaunch } from '../../../stand-ins/home-launch';

/**
 * Session-affecting Extensions offered as per-task toggles (EX13/EX17). Includes a
 * default-enabled Extension, a default-off Extension with a schema-driven option field,
 * and a `[[ui_plugins]]`-only workspace surface the dialog must filter out.
 */
const OFFERED_EXTENSIONS: LaunchExtensionOption[] = [
  {
    name: 'spec-review',
    title: 'Spec Review',
    affectsSessions: true,
    enabledByDefault: true,
  },
  {
    name: 'figma-wireframing',
    title: 'Figma Wireframing',
    affectsSessions: true,
    enabledByDefault: false,
    optionsSchema: [
      { key: 'window', type: 'string', label: 'Window', default: '14d' },
      {
        key: 'fidelity',
        type: 'enum',
        label: 'Fidelity',
        enum: ['low', 'medium', 'high'],
        default: 'medium',
      },
    ],
    storedOptions: { window: '14d' },
  },
  // `[[ui_plugins]]`-only workspace surface — never offered as a per-task toggle.
  {
    name: 'dashboard-panel',
    title: 'Dashboard Panel',
    affectsSessions: false,
    enabledByDefault: false,
  },
];

export default {
  title: 'Task Feed/LaunchOptionsModal',
  component: LaunchOptionsModal,

  parameters: {
    layout: 'fullscreen',
  },

  // The page canvas of the selected theme under the backdrop, so a light
  // dialog is seen over a light page (POP-20), as in the app.
  decorators: [
    (Story: () => any) => (
      <div class="relative h-screen w-full bg-surface-page">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof LaunchOptionsModal>;

type Story = StoryObj<typeof LaunchOptionsModal>;

/** Default open state showing all options. */
export const Default: Story = {
  args: {
    isOpen: true,
    onClose: () => console.log('Close'),
    onApply: (options: LaunchOptions) => console.log('Apply:', options),
  },
};

/**
 * The per-task Extensions toggle section populated (EX13/EX17). Session-affecting
 * Extensions are offered as toggles; the default-off `figma-wireframing` reveals its
 * schema-driven option fields (a text `window` + an enum `fidelity`) once enabled,
 * while the `[[ui_plugins]]`-only `dashboard-panel` is filtered out.
 */
export const WithExtensions: Story = {
  args: {
    isOpen: true,
    onClose: () => console.log('Close'),
    onApply: (options: LaunchOptions) => console.log('Apply:', options),
    extensions: OFFERED_EXTENSIONS,
  },
};

/** Closed state (nothing visible). */
export const Closed: Story = {
  args: {
    isOpen: false,
    onClose: () => {},
    onApply: () => {},
  },
};

/**
 * The dashboard's draft card dialog with every POP-29 section of a task: one
 * Account row per agent of the draft (synthetic accounts), Fleet over two
 * connected servers, and Scheduling (its preview over a fixture validator).
 */
const launch = createFixtureLaunch();
const accounts = {
  agents: ['claude', 'codex'],
  load: (agent: string) => launch.catalog()!.source.loadAccounts!(agent),
};
const scheduling = () =>
  new SchedulingVM({ validateSchedule: launch.validateSchedule, debounceMs: 50 });

export const AccountFleetScheduling: Story = {
  render: () => (
    <LaunchOptionsModal
      isOpen
      onClose={() => {}}
      onApply={() => {}}
      accounts={accounts}
      fleet={launch.fleet()!}
      schedulingVM={scheduling()}
      onSchedule={async () => {}}
    />
  ),
};

/** Scheduling on with a cron expression: the Apply button reads Schedule and the next fires show. */
export const SchedulingPreview: Story = {
  render: AccountFleetScheduling.render!,
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const body = within(canvasElement.ownerDocument.body);
    await userEvent.click(await body.findByTestId('scheduling-enable-toggle'));
    await userEvent.type(await body.findByTestId('scheduling-cron-input'), '0 * * * *');
    await expect(await body.findByTestId('launch-options-apply')).toHaveTextContent('Schedule');
  },
};

/** The server refused to keep the scheduled task: the dialog stays open and says why. */
export const ScheduleRefused: Story = {
  render: () => (
    <LaunchOptionsModal
      isOpen
      onClose={() => {}}
      onApply={() => {}}
      fleet={launch.fleet()!}
      schedulingVM={scheduling()}
      onSchedule={async () => {
        throw new Error('A scheduled task with this name already exists.');
      }}
    />
  ),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const body = within(canvasElement.ownerDocument.body);
    await userEvent.click(await body.findByTestId('scheduling-enable-toggle'));
    await userEvent.type(await body.findByTestId('scheduling-cron-input'), '@daily');
    await userEvent.click(await body.findByTestId('launch-options-apply'));
    await expect(await body.findByTestId('launch-schedule-error')).toBeVisible();
  },
};

/** No server is connected: Fleet says the task runs on this machine. */
export const FleetNoServers: Story = {
  render: () => (
    <LaunchOptionsModal
      isOpen
      onClose={() => {}}
      onApply={() => {}}
      fleet={createFixtureLaunch({ servers: [] }).fleet()!}
    />
  ),
};

/** The connected servers could not be read: Fleet says so and offers this machine. */
export const FleetUnreadable: Story = {
  render: () => (
    <LaunchOptionsModal
      isOpen
      onClose={() => {}}
      onApply={() => {}}
      fleet={createFixtureLaunch({ serversError: 'GET /api/v1/fleet/servers: 502' }).fleet()!}
    />
  ),
};
