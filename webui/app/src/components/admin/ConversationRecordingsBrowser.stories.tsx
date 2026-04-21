/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Storybook stories for the member-folder conversation recordings browser.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { ConversationRecordingsBrowser } from './ConversationRecordingsBrowser';
import { createTeamObservabilitySampleSnapshot } from './team-observability-sample-data';
import type { TeamObservabilitySnapshot } from '~/viewmodel/team-management-observability-vm';

const RecordingsStory = (props: {
  snapshot: TeamObservabilitySnapshot | null;
  initialMemberId?: string;
}) => (
  <ConversationRecordingsBrowser
    snapshot={props.snapshot}
    initialMemberId={props.initialMemberId}
    onOpenRecording={() => {}}
  />
);

export default {
  title: 'Components/Admin/ConversationRecordingsBrowser',
  component: RecordingsStory,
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
} satisfies Meta<typeof RecordingsStory>;

type Story = StoryObj<typeof RecordingsStory>;

export const FolderList: Story = {
  args: {
    snapshot: createTeamObservabilitySampleSnapshot('7d'),
  },
};

export const SelectedMember: Story = {
  args: {
    snapshot: createTeamObservabilitySampleSnapshot('7d'),
    initialMemberId: 'member-katherine',
  },
};

export const EmptyIndex: Story = {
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
