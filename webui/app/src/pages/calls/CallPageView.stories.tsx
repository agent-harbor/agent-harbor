/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/calls/{id}` (WCALL-AREQ7) over the stand-ins, no network: ringing here,
 * answered in this tab, held on another device, and ended; and opened from a
 * ring's system notification (marked to answer, WCALL-AREQ3), which answers.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { VoiceCallRecord } from '@agent-harbor/rest-client';

import {
  STORY_CALL_RECORDS,
  STORY_URGENT_RING,
  createStandInCallPageServices,
} from '../../stand-ins/calls';
import { CallPageView } from './CallPageView';
import { createCallPageVM } from './call-page-vm';

const meta: Meta<typeof CallPageView> = {
  title: 'Pages/Call',
  component: CallPageView,
  parameters: { layout: 'fullscreen' },
};
export default meta;
type Story = StoryObj<typeof CallPageView>;

const page = (
  id: string,
  options: Parameters<typeof createStandInCallPageServices>[0] = {},
  display?: string,
  answerOnOpen = false,
) => (
  <CallPageView
    vm={createCallPageVM(createStandInCallPageServices(options), {
      id: () => id,
      display: () => display,
      answerOnOpen: () => answerOnOpen,
    })}
  />
);

/** The ring, full size, while it rings here. */
export const Ringing: Story = {
  render: () => page(STORY_URGENT_RING.ringId, { rings: [STORY_URGENT_RING] }),
};

/** The call this tab answered, in the call panel. */
export const InThisTab: Story = {
  render: () => page(STORY_URGENT_RING.ringId, { answered: STORY_URGENT_RING }),
};

/** A call held on another device: its state, and no audio here. */
export const OnAnotherDevice: Story = {
  render: () => {
    const { endedAt: _ended, ...live } = STORY_CALL_RECORDS.find(
      r => r.recordId === 'urgent-answered',
    )!;
    return page('urgent-answered', { records: () => [live as VoiceCallRecord] });
  },
};

/** After the call: its record. */
export const Ended: Story = { render: () => page('urgent-answered') };

/**
 * Opened from the ring's notification with the microphone blocked: the page
 * asked for it at once, so the ring stays, with the blocked notice.
 */
export const FromNotificationMicrophoneBlocked: Story = {
  render: () =>
    page(
      STORY_URGENT_RING.ringId,
      { rings: [STORY_URGENT_RING], microphone: 'denied' },
      undefined,
      true,
    ),
};

/** Opened from the notification after another device answered: the page says so. */
export const FromNotificationAnsweredElsewhere: Story = {
  render: () => {
    const { endedAt: _ended, ...live } = STORY_CALL_RECORDS.find(
      r => r.recordId === 'urgent-answered',
    )!;
    return page('urgent-answered', { records: () => [live as VoiceCallRecord] }, undefined, true);
  },
};
