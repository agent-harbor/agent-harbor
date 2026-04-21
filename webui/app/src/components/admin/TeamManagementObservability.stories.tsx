/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Storybook stories for TeamManagementObservability.
 *
 * The feature is UI-first while backend endpoints are still placeholders, so
 * stories render deterministic snapshots with no API calls.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { createSignal } from 'solid-js';

import { TeamManagementObservability } from './TeamManagementObservability';
import { createTeamObservabilitySampleSnapshot } from './team-observability-sample-data';
import type {
  TeamObservabilitySnapshot,
  TeamUsagePeriod,
} from '~/viewmodel/team-management-observability-vm';

const TeamManagementStory = (props: { snapshot: TeamObservabilitySnapshot | null }) => {
  const [period, setPeriod] = createSignal<TeamUsagePeriod>(props.snapshot?.period ?? '7d');
  const currentSnapshot = () =>
    props.snapshot === null ? null : createTeamObservabilitySampleSnapshot(period());

  return <TeamManagementObservability snapshot={currentSnapshot()} onPeriodChange={setPeriod} />;
};

export default {
  title: 'Components/Admin/TeamManagementObservability',
  component: TeamManagementStory,
  parameters: {
    layout: 'fullscreen',
  },
  decorators: [
    (Story: () => any) => (
      <div class="min-h-screen bg-gray-950 p-6">
        <Story />
      </div>
    ),
  ],
  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof TeamManagementStory>;

type Story = StoryObj<typeof TeamManagementStory>;

export const Loaded: Story = {
  args: {
    snapshot: createTeamObservabilitySampleSnapshot('7d'),
  },
};

export const DailySlice: Story = {
  args: {
    snapshot: createTeamObservabilitySampleSnapshot('24h'),
  },
};

export const QuarterlySlice: Story = {
  args: {
    snapshot: createTeamObservabilitySampleSnapshot('90d'),
  },
};

export const Empty: Story = {
  args: {
    snapshot: {
      generatedAt: '2026-04-21T08:20:00Z',
      period: '7d',
      workspaces: [],
      members: [],
      subscriptions: [],
      usageByAgentModel: [],
      recordings: [],
    },
  },
};

export const EndpointPlaceholder: Story = {
  args: {
    snapshot: null,
  },
};
