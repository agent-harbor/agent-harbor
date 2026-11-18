/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One conversation turn, as the task page's chat history and the home page's
 * Manager conversation show it.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { ConversationTurnCard } from './ConversationTurnCard';

const meta = {
  title: 'Home/Conversation turn',
  component: ConversationTurnCard,
  decorators: [
    (Story: () => any) => (
      <div class="max-w-3xl bg-surface-page p-4">
        <Story />
      </div>
    ),
  ],
} satisfies Meta<typeof ConversationTurnCard>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The operator's turn. */
export const Yours: Story = {
  args: {
    speaker: 'You',
    role: 'operator',
    mine: true,
    content:
      'I keep telling agents in different sessions about requirements and then I forget where I asked. I want a level-triggered ledger for AREQs.',
    timestamp: '08:02',
  },
};

/** The Manager's turn, with the fork that served it. */
export const Manager: Story = {
  args: {
    speaker: 'Manager',
    role: 'manager',
    mine: false,
    content:
      'Proposed **FM-AREQ39..FM-AREQ44** (the AREQ ledger and the undelivered inventory) in `specs/Manager-Agent.md`. Two are waiting for your approval in the changes sidebar.',
    timestamp: '08:12',
    meta: <span class="font-mono">fork-a1</span>,
  },
};

/** A web chat turn, as the task page's chat history shows it, with its sources. */
export const WithCitations: Story = {
  args: {
    speaker: 'assistant',
    role: 'assistant',
    mine: false,
    model: 'gpt-5',
    content: 'Level-triggered means the ledger is recomputed from the records each time [1].',
    timestamp: '2026-11-18 08:20',
    citations: [
      { url: 'https://example.test/level-triggered', title: 'Level- vs edge-triggered', marker: 1 },
    ],
  },
};
