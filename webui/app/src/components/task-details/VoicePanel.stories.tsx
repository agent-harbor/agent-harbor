/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for VoicePanel.
 *
 * Demonstrates voice panel with various session states.
 *
 * Stories: Idle, Listening, Thinking, WithTranscript
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { VoicePanel } from '@agent-harbor/webui-shared/components/task-details/VoicePanel';
import type {
  AssistantFinding,
  TranscriptSegment,
} from '@agent-harbor/webui-shared/components/task-details/VoicePanel';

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

const sampleFindings: AssistantFinding[] = [
  {
    id: 'context',
    assistant: 'Context scout',
    summary: 'Found active task agent-harbor/voice-call with failing WebUI coverage.',
    status: 'reported',
    timestamp: 12,
  },
  {
    id: 'screen',
    assistant: 'Screen scout',
    summary: 'Current page appears to be the task details view with terminal output visible.',
    status: 'running',
    timestamp: 22,
  },
];

const ttsEngines = [
  {
    id: 'piper',
    label: 'Piper',
    availability: 'available' as const,
    voices: [
      { id: 'lessac', label: 'Lessac' },
      { id: 'amy', label: 'Amy' },
    ],
  },
  {
    id: 'kokoro',
    label: 'Kokoro',
    availability: 'unavailable' as const,
    reason: 'model not provisioned',
    voices: [{ id: 'af-heart', label: 'AF Heart' }],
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
    <VoicePanel
      status="listening"
      duration={12}
      transcription="Can you help me refactor the..."
      audioMode="hold-to-talk"
      microphonePermission="granted"
      screenContextPermission="prompt"
      screenContextMode="metadata"
      ttsEngines={ttsEngines}
      selectedTtsEngineId="piper"
      selectedTtsVoiceId="lessac"
    />
  ),
};

/**
 * Thinking state while transcription is being analyzed.
 */
export const Thinking: Story = {
  render: () => (
    <VoicePanel
      status="thinking"
      duration={15}
      transcription="Can you help me refactor the authentication module?"
      audioMode="push-to-talk"
      microphonePermission="granted"
      screenContextPermission="granted"
      screenContextMode="screenshot-ocr"
      ttsEngines={ttsEngines}
      selectedTtsEngineId="piper"
      selectedTtsVoiceId="lessac"
      callState={{
        callId: 'call-webui-1',
        connectionState: 'thinking',
        sourceLabel: 'WebUI task details',
        nextSequence: 3,
        completedTurns: 1,
        closed: false,
      }}
    />
  ),
};

/**
 * Full transcript history with multiple exchanges between user and agent.
 */
export const WithTranscript: Story = {
  render: () => (
    <VoicePanel
      status="assistant-speaking"
      duration={45}
      transcript={sampleTranscript}
      assistantFindings={sampleFindings}
      audioMode="always-on"
      leaderPhrase="Harbor"
      wakePhrase="please"
      microphonePermission="granted"
      screenContextPermission="granted"
      screenContextMode="vision-summary"
      ttsEngines={ttsEngines}
      selectedTtsEngineId="piper"
      selectedTtsVoiceId="lessac"
      callState={{
        callId: 'call-webui-2',
        connectionState: 'assistant-speaking',
        sourceLabel: 'WebUI task details',
        nextSequence: 6,
        completedTurns: 4,
        closed: false,
      }}
    />
  ),
};
