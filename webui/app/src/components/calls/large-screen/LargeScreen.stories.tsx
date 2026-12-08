/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Large-screen mode (specs/WebUI-PRD.md WCALL-AREQ9), Storybook first
 * (VCP-M1k; ux-home, 2026-11-30): at a 1920 × 1080 viewport over the calls'
 * stand-in, with no network. A call in progress, the verdict card, "Done"
 * with Undo, a companion display and a ring banner.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { createCallVM, type CallVerdict } from '~/lib/voice/calls/call';
import { STORY_ANSWERED_AT, createStandInCall } from '~/stand-ins/calls';
import { LargeRingBanner } from './LargeRingBanner';
import { LargeScreenCall } from './LargeScreenCall';
import { LargeVerdictCard } from './LargeVerdictCard';

const meta: Meta<typeof LargeScreenCall> = {
  title: 'Calls/LargeScreen',
  component: LargeScreenCall,
  parameters: { layout: 'fullscreen' },
  globals: { viewport: { value: 'tv1080', isRotated: false } },
};
export default meta;
type Story = StoryObj<typeof LargeScreenCall>;

const VERDICT_TEXT = `# Verdict
## Question
Retry the fes-m13 landing once more, or hold the branch?
## Decision
Hold the branch until upload_dialog.spec.ts is fixed.
## Reasoning
The same test failed twice; a third run would only repeat it.
## Conditions and follow-ups
The session files an issue on the test; the Manager tells its owner today.
## Still open
Who owns the test.
## Confidence
Low: turns 2 and 4.
`;

const VERDICT: CallVerdict = {
  n: 1,
  state: 'to_confirm',
  text: VERDICT_TEXT,
  confidence: 'low',
  confidenceTurns: [2, 4],
};

function call(audioOn?: string) {
  const standIn = createStandInCall();
  const vm = createCallVM(standIn.services, {
    callId: 'call-1',
    title: 'The fes-m13 landing failed twice',
    answeredAt: STORY_ANSWERED_AT,
  });
  return <LargeScreenCall vm={vm} microphone="live" audioOn={audioOn} />;
}

function verdictPage() {
  return (
    <div class="flex min-h-screen items-center bg-surface-page px-[5vw] py-[5vh]">
      <LargeVerdictCard verdict={VERDICT} onAnswer={() => {}} />
    </div>
  );
}

/** A call in progress: the state, the microphone and the last two turns. */
export const CallInProgress: Story = { render: () => call() };

/** The verdict card: a low confidence above the decision, then Confirm, Change and Discard. */
export const VerdictCard: Story = {
  render: verdictPage,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByTestId('large-verdict-confirm')).toHaveFocus();
  },
};

/** After Confirm: "Done", with Undo for 10 s. */
export const DoneWithUndo: Story = {
  render: verdictPage,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByTestId('large-verdict-confirm'));
    await expect(canvas.getByTestId('large-verdict-undo')).toBeVisible();
  },
};

/** A companion display: the call held on another surface, with no audio here. */
export const CompanionDisplay: Story = { render: () => call('Phone') };

/** A ring while the screen shows a call: a banner across the top that never takes the focus. */
export const RingBanner: Story = {
  render: () => (
    <>
      {call()}
      <LargeRingBanner
        kind="urgent"
        title="A force-push to dev"
        whyNow="It starts in ten minutes."
        answer={() => {}}
        decline={() => {}}
      />
    </>
  ),
};
