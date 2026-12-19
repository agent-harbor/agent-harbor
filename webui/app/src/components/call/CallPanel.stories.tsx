/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for CallPanel (VUC-D1.6): a call in progress, with a
 * finding and timings, and a call that ended with a decision. Props only.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { CallPanel, type CallPanelEntry } from './CallPanel';

const entries: CallPanelEntry[] = [
  {
    type: 'transcript',
    role: 'assistant',
    turn: 0,
    text: 'The study waits on the talker redeploy. Should we wait for 2492? If this can wait, say later.',
  },
  { type: 'transcript', role: 'user', turn: 1, text: 'Which job is it on?' },
  {
    type: 'transcript',
    role: 'assistant',
    turn: 1,
    text: 'Merge matrices, running since 23:39. Let me check if it moved.',
  },
  { type: 'finding', turn: 1, text: 'Merge matrices is still running on both Linux and Darwin.' },
];

const brief =
  '# Call brief: the voice talker redeploy\n\n## Facts\n\n- Opened 24 November 14:53 (source: sources/infra-2492.json)\n';

export default {
  title: 'Voice/CallPanel',
  component: CallPanel,
  decorators: [
    (Story: () => any) => (
      <div class="w-[1000px] bg-surface-page p-6">
        <Story />
      </div>
    ),
  ],
  parameters: { layout: 'centered' },
  args: { talker: 'minicpm', entries, brief, decisions: [], onHangup: () => undefined },
} satisfies Meta<typeof CallPanel>;

type Story = StoryObj<typeof CallPanel>;

export const InCall: Story = {
  args: {
    state: 'assistant-speaking',
    timings: [
      { turn: 0, what: 'opening', secs: 2.1 },
      { turn: 1, what: 'reply', secs: 1.62 },
      { turn: 1, what: 'finding', secs: 9.4 },
    ],
  },
};

export const ThinkingAssistantActivity: Story = {
  args: {
    state: 'listening',
    timings: [],
    brain: [
      {
        turn: 1,
        state: 'finding',
        question: 'Which job is it on?',
        text: 'Merge matrices is still running on both Linux and Darwin.',
        secs: 9.4,
      },
      { turn: 2, state: 'nothing', question: 'Okay.', secs: 3.2 },
      { turn: 3, state: 'asked', question: 'Has it merged?' },
    ],
  },
};

export const ThinkingAssistantActivityClean: Story = {
  args: {
    ...ThinkingAssistantActivity.args,
    prototype: false,
  },
};

export const CascadeListening: Story = {
  args: { state: 'listening', talker: 'cascade', timings: [] },
};

export const Ended: Story = {
  args: {
    state: 'ended',
    endedReason: 'user_requested',
    timings: [{ turn: 1, what: 'reply', secs: 1.62 }],
    decisions: [
      { turn: 3, text: 'Wait for infra#2492 to land and deploy through the host config.' },
    ],
  },
};

export const EndedClean: Story = {
  args: {
    ...Ended.args,
    prototype: false,
  },
};
