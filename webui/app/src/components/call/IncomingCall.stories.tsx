/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for IncomingCall (VUC-D1.6): an urgent call ringing and
 * a call request. Props only: no audio, no network.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { IncomingCall } from './IncomingCall';

const ring = {
  call_id: 'call-story',
  title: "The voice talker's redeploy, infra#2492, has queued on CI for a day and a half",
  situation:
    'Infra PR 2492 redeploys the voice talker; its checks have queued for hours before each stage.',
  why_now:
    "The nudging study's last cell and the call demo's GPU windows both wait on this one redeploy.",
  talker: 'minicpm',
};

const noop = () => undefined;

export default {
  title: 'Voice/IncomingCall',
  component: IncomingCall,
  decorators: [
    (Story: () => any) => (
      <div class="w-[560px] bg-surface-page p-6">
        <Story />
      </div>
    ),
  ],
  parameters: { layout: 'centered' },
  args: { ring, answer: noop, decline: noop, later: noop, textMe: noop },
} satisfies Meta<typeof IncomingCall>;

type Story = StoryObj<typeof IncomingCall>;

export const UrgentRinging: Story = { args: { kind: 'urgent' } };
export const CallRequest: Story = {
  args: { kind: 'call_request', ring: { ...ring, why_now: undefined } },
};
