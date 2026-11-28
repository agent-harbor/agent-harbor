/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the inbox chips (Inbox Prioritization M5).
 *
 * The chips render with hardcoded props and need no providers. Every state
 * the inbox view model can give them is covered:
 * - priority: urgent, high, low (normal renders nothing)
 * - warmth on an item's page: an exact countdown, a learned "likely warm",
 *   expiring with its countdown, cold; and nothing for a neutral surface
 * - warmth on a card: the compact "warm 12m"
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { PriorityChip, WarmthChip } from '@agent-harbor/webui-shared/components/inbox/InboxChips';

/** A fixed server now, so the countdowns are stable in snapshots. */
const NOW = Date.parse('2026-11-04T21:00:00Z');
const inSeconds = (secs: number) => new Date(NOW + secs * 1000).toISOString();

export default {
  title: 'Components/Inbox/Chips',
  decorators: [
    (Story: () => any) => (
      <div class="flex flex-wrap items-center gap-2 bg-surface-page p-4">
        <Story />
      </div>
    ),
  ],
  parameters: { layout: 'centered' },
} satisfies Meta;

type Story = StoryObj;

export const Priorities: Story = {
  render: () => (
    <>
      <PriorityChip priority="urgent" />
      <PriorityChip priority="high" />
      <PriorityChip priority="normal" />
      <PriorityChip priority="low" />
    </>
  ),
};

export const WarmthOnTheItemPage: Story = {
  render: () => (
    <>
      <WarmthChip
        warmth={{ state: 'warm', confidence: 'exact', deadline: inSeconds(192) }}
        serverNowMs={NOW}
      />
      <WarmthChip
        warmth={{ state: 'warm', confidence: 'learned', deadline: inSeconds(1800) }}
        serverNowMs={NOW}
      />
      <WarmthChip
        warmth={{ state: 'expiring', confidence: 'estimated', deadline: inSeconds(41) }}
        serverNowMs={NOW}
      />
      <WarmthChip warmth={{ state: 'cold', confidence: 'exact' }} serverNowMs={NOW} />
      <WarmthChip warmth={{ state: 'neutral', confidence: 'estimated' }} serverNowMs={NOW} />
    </>
  ),
};

export const WarmthOnACard: Story = {
  render: () => (
    <WarmthChip
      warmth={{ state: 'warm', confidence: 'exact', deadline: inSeconds(12 * 60 + 30) }}
      serverNowMs={NOW}
      compact
    />
  ),
};
