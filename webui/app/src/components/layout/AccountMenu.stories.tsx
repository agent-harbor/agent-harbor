/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for AccountMenu — header dropdown for executors,
 * manager agent, and account info. Local and platform variants.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';
import { AccountMenu } from './AccountMenu';
import type { AccountMenuData } from '@agent-harbor/webui-shared/viewmodel/account-menu-vm';

const localData: AccountMenuData = {
  mode: 'local',
  teams: [
    {
      id: 'local',
      name: 'Local',
      role: 'admin',
      executors: [
        { id: 'mac-build-01', name: 'mac-build-01', os: 'macos', status: 'available' },
        { id: 'mac-dev-02', name: 'mac-dev-02', os: 'macos', status: 'available' },
        { id: 'linux-runner-1', name: 'linux-runner-1', os: 'linux', status: 'available' },
        { id: 'linux-runner-2', name: 'linux-runner-2', os: 'linux', status: 'busy' },
        { id: 'linux-gpu-01', name: 'linux-gpu-01', os: 'linux', status: 'available' },
      ],
      manager: {
        isOnline: true,
        channels: [
          {
            network: 'Slack',
            handle: '@agent-harbor-bot',
            status: 'online',
            url: 'https://slack.com/app_redirect?channel=C123',
          },
          {
            network: 'Discord',
            handle: 'AgentHarbor#1234',
            status: 'online',
            url: 'https://discord.com/channels/123/456',
          },
          { network: 'Email', handle: 'manager@agent-harbor.local', status: 'offline' },
        ],
      },
    },
  ],
};

const platformData: AccountMenuData = {
  mode: 'platform',
  user: { name: 'Zahary Karadjov', email: 'zahary@blocksense.network' },
  teams: [
    {
      id: 'team-1',
      name: 'Blocksense Core',
      role: 'admin',
      executors: [
        { id: 'bs-mac-01', name: 'bs-mac-01', os: 'macos', status: 'available' },
        { id: 'bs-linux-01', name: 'bs-linux-01', os: 'linux', status: 'available' },
        { id: 'bs-linux-02', name: 'bs-linux-02', os: 'linux', status: 'busy' },
        { id: 'bs-linux-03', name: 'bs-linux-03', os: 'linux', status: 'available' },
        { id: 'bs-win-01', name: 'bs-win-01', os: 'windows', status: 'offline' },
      ],
      manager: {
        isOnline: true,
        channels: [
          {
            network: 'Slack',
            handle: '@blocksense-bot',
            status: 'online',
            url: 'https://blocksense.slack.com/app',
          },
          {
            network: 'GitHub',
            handle: '@blocksense-agent',
            status: 'online',
            url: 'https://github.com/blocksense-network',
          },
        ],
      },
    },
    {
      id: 'team-2',
      name: 'Agent Harbor OSS',
      role: 'operator',
      executors: [
        { id: 'ah-linux-01', name: 'ah-linux-01', os: 'linux', status: 'available' },
        { id: 'ah-linux-02', name: 'ah-linux-02', os: 'linux', status: 'available' },
      ],
      manager: {
        isOnline: false,
        channels: [{ network: 'Discord', handle: 'AH-Manager#5678', status: 'offline' }],
      },
    },
  ],
};

export default {
  title: 'Components/Layout/AccountMenu',
  component: AccountMenu,
  decorators: [
    (Story: () => any) => (
      <div class="flex justify-end p-4 bg-surface-page min-h-[400px]">
        <Story />
      </div>
    ),
  ],
  parameters: { layout: 'fullscreen' },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof AccountMenu>;

type Story = StoryObj<typeof AccountMenu>;

/** Local mode — hamburger menu with executors and manager. */
export const LocalMode: Story = {
  args: { data: localData },
};

/** Platform mode — user avatar with team sections. */
export const PlatformMode: Story = {
  args: { data: platformData },
};

/** No executors enrolled. */
export const NoExecutors: Story = {
  args: {
    data: {
      mode: 'local',
      teams: [
        {
          id: 'local',
          name: 'Local',
          role: 'admin',
          executors: [],
          manager: { isOnline: false, channels: [] },
        },
      ],
    },
  },
};

/** A play function: open the menu with its trigger, as the operator does. */
async function openMenu({ canvasElement }: { canvasElement: HTMLElement }) {
  const trigger = canvasElement.querySelector<HTMLElement>('button[aria-haspopup="menu"]')!;
  await userEvent.click(trigger);
  await expect(within(canvasElement).getByRole('button', { expanded: true })).toBeInTheDocument();
}

/** Local mode with the menu open: executors and the manager. */
export const LocalModeOpen: Story = {
  args: { data: localData },
  play: openMenu,
};

/** Platform mode with the menu open: the user and the team sections. */
export const PlatformModeOpen: Story = {
  args: { data: platformData },
  play: openMenu,
};
