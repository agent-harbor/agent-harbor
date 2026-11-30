/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ring toast (WebUI-PRD.md WCALL-AREQ1–3) in each of its states, fed from
 * the calls' stand-in (never the network): an urgent call and a call request
 * ringing, both at once, answered on another device, missed, a blocked
 * microphone, and an address that is not a secure context.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { createRingsVM } from '~/lib/voice/calls/rings';
import {
  STORY_CALL_REQUEST_RING,
  STORY_URGENT_RING,
  type StandInCallsOptions,
  createStandInCalls,
} from '~/stand-ins/calls';
import { RingToast } from './RingToast';

const meta: Meta<typeof RingToast> = {
  title: 'Calls/Ring toast',
  component: RingToast,
  parameters: { layout: 'fullscreen' },
};
export default meta;

type Story = StoryObj<typeof RingToast>;

function toast(options: StandInCallsOptions, platform: 'mac' | 'other' = 'mac') {
  const calls = createStandInCalls(options);
  const vm = createRingsVM(calls.services);
  return (
    <div class="min-h-[480px] bg-surface-page">
      <RingToast
        vm={vm}
        platform={platform}
        microphoneHelpUrl="https://support.mozilla.org/kb/how-manage-your-camera-and-microphone-permissions"
      />
    </div>
  );
}

export const UrgentCall: Story = {
  render: () => toast({ rings: [STORY_URGENT_RING] }),
};

export const CallRequest: Story = {
  render: () => toast({ rings: [STORY_CALL_REQUEST_RING] }, 'other'),
};

export const TwoRinging: Story = {
  render: () => toast({ rings: [STORY_URGENT_RING, STORY_CALL_REQUEST_RING] }),
};

export const AnsweredElsewhere: Story = {
  render: () =>
    toast({
      rings: [STORY_URGENT_RING],
      then: [
        {
          event: 'ring_ended',
          ringId: STORY_URGENT_RING.ringId,
          outcome: 'answered',
          by: { id: 'phone', label: 'iPhone 13 mini' },
        },
      ],
    }),
};

export const Missed: Story = {
  render: () =>
    toast({
      rings: [STORY_CALL_REQUEST_RING],
      then: [
        { event: 'ring_ended', ringId: STORY_CALL_REQUEST_RING.ringId, outcome: 'unanswered' },
      ],
    }),
};

export const MicrophoneBlocked: Story = {
  render: () => toast({ rings: [STORY_URGENT_RING], microphone: 'denied' }),
  play: async ({ canvasElement }) => {
    const answer = [...canvasElement.querySelectorAll('button')].find(button =>
      button.textContent?.startsWith('Answer'),
    );
    answer?.click();
  },
};

export const InsecureAddress: Story = {
  render: () => toast({ rings: [STORY_URGENT_RING], secureContext: false }),
};
