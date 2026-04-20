/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for VoicePanel.
 *
 * Demonstrates voice panel with various session states.
 *
 * Stories: Idle, Listening, Processing, WithTranscript
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { VoicePanel } from './VoicePanel';
import type { TranscriptSegment } from './VoicePanel';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/VoicePanel',
  component: VoicePanel,

  decorators: [
    (Story: () => any) => (
      <div class="w-[500px] p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof VoicePanel>;

type Story = StoryObj<typeof VoicePanel>;

// =============================================================================
// Fixtures
// =============================================================================

const sampleTranscript: TranscriptSegment[] = [
  {
    text: 'Can you help me refactor the authentication module?',
    speaker: 'user',
    timestamp: 0,
  },
  {
    text: 'Of course! I can see the auth module in src/auth/. What specific changes would you like to make?',
    speaker: 'agent',
    timestamp: 5,
  },
  {
    text: 'I want to split the OAuth provider into separate files for each provider.',
    speaker: 'user',
    timestamp: 18,
  },
  {
    text: 'That makes sense. I will create separate files for Google, GitHub, and custom OAuth providers, extracting the shared logic into a base class.',
    speaker: 'agent',
    timestamp: 25,
  },
];

// =============================================================================
// Stories
// =============================================================================

/**
 * Idle state with no active voice session.
 */
export const Idle: Story = {
  render: () => <VoicePanel status="idle" duration={0} />,
};

/**
 * Listening state with pulsing microphone animation.
 */
export const Listening: Story = {
  render: () => (
    <VoicePanel status="listening" duration={12} transcription="Can you help me refactor the..." />
  ),
};

/**
 * Processing state while transcription is being analyzed.
 */
export const Processing: Story = {
  render: () => (
    <VoicePanel
      status="processing"
      duration={15}
      transcription="Can you help me refactor the authentication module?"
    />
  ),
};

/**
 * Full transcript history with multiple exchanges between user and agent.
 */
export const WithTranscript: Story = {
  render: () => <VoicePanel status="idle" duration={45} transcript={sampleTranscript} />,
};
