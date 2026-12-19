/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Large-screen mode (specs/WebUI-PRD.md WCALL-AREQ9), Storybook first
 * (VCP-M1k; ux-home, 2026-11-30): at a 1920 × 1080 viewport over the calls'
 * stand-in, with no network. A call in progress and an inbox voice mode
 * call's item, the verdict card, "Done" with Undo (and its countdown as text
 * with motion off), the Change editor and Back out of it, a delegated
 * decision, a companion display and a ring banner, which its play function
 * checks covers none of the call.
 */

import type { JSX } from 'solid-js';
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

function call(
  view: {
    audioOn?: string;
    item?: { n: number; total: number; title: string };
    ring?: JSX.Element;
  } = {},
) {
  const standIn = createStandInCall();
  const vm = createCallVM(standIn.services, {
    callId: 'call-1',
    title: 'The fes-m13 landing failed twice',
    answeredAt: STORY_ANSWERED_AT,
  });
  return <LargeScreenCall vm={vm} microphone="live" {...view} />;
}

/** A verdict card alone, in a large-screen subtree (the 6 px focus ring). */
function verdictPage(verdict: CallVerdict = VERDICT, motion?: boolean) {
  return (
    <div
      class="flex min-h-screen items-center bg-surface-page px-[5vw] py-[5vh]"
      data-display="large"
    >
      <LargeVerdictCard verdict={verdict} onAnswer={() => {}} motion={motion} />
    </div>
  );
}

/** Whether two boxes share any area. */
function overlaps(a: DOMRect, b: DOMRect): boolean {
  return a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom;
}

/** A call in progress: the state, the microphone and the last two turns. */
export const CallInProgress: Story = { render: () => call() };

/** The verdict card: a low confidence above the decision, then Confirm, Change and Discard. */
export const VerdictCard: Story = {
  render: () => verdictPage(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByTestId('large-verdict-confirm')).toHaveFocus();
  },
};

/** After Confirm: "Done", with Undo for 10 s. */
export const DoneWithUndo: Story = {
  render: () => verdictPage(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByTestId('large-verdict-confirm'));
    await expect(canvas.getByTestId('large-verdict-undo')).toBeVisible();
  },
};

/** A companion display: the call held on another surface, with no audio here. */
export const CompanionDisplay: Story = { render: () => call({ audioOn: 'Phone' }) };

/** An inbox voice mode call: its item, "Item 2 of 5: <title>", under the call's title. */
export const InboxItem: Story = {
  render: () => call({ item: { n: 2, total: 5, title: 'The release branch' } }),
};

/** Change opens the verdict's text; Back (Escape) closes it and sends nothing. */
export const ChangeEditor: Story = {
  render: () => verdictPage(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByTestId('large-verdict-change'));
    const editor = canvas.getByTestId('large-verdict-editor');
    await expect(editor).toBeVisible();
    editor.focus();
    await userEvent.keyboard('{Escape}');
    await expect(canvas.queryByTestId('large-verdict-editor')).toBeNull();
    await expect(canvas.getByTestId('large-verdict-confirm')).toHaveFocus();
  },
};

/** With motion off, Undo's countdown is text: "10 s left to undo". */
export const MotionOffCountdown: Story = {
  render: () => verdictPage(VERDICT, false),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByTestId('large-verdict-confirm'));
    await expect(canvas.getByTestId('large-verdict-countdown-text')).toHaveTextContent(
      /s left to undo$/,
    );
  },
};

/** A decision the user delegated: "Recorded as decided", with nothing to confirm. */
export const Delegated: Story = {
  render: () => verdictPage({ ...VERDICT, state: 'delegated', confidence: 'high' }),
};

/**
 * A ring while the screen shows a call: a banner at the top of the call's column,
 * in its flow, that never takes the focus and covers none of the call (ux-home,
 * 2026-12-09: a banner laid over the call hid its title and state).
 */
export const RingBanner: Story = {
  render: () =>
    call({
      ring: (
        <LargeRingBanner
          kind="urgent"
          title="A force-push to dev"
          whyNow="It starts in ten minutes."
          answer={() => {}}
          decline={() => {}}
        />
      ),
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const banner = canvas.getByTestId('large-ring-banner').getBoundingClientRect();
    const content = [
      canvas.getByRole('heading', { level: 1 }),
      canvas.getByTestId('large-call-state'),
      canvas.getByTestId('large-call-microphone'),
      ...canvas.queryAllByTestId('large-call-turn'),
    ];
    await expect(content.length).toBeGreaterThanOrEqual(3);
    for (const element of content) {
      await expect(overlaps(banner, element.getBoundingClientRect())).toBe(false);
    }
  },
};

/** The Change editor open: the verdict's text to edit, Confirm and Cancel below it. */
export const ChangeEditorOpen: Story = {
  render: () => verdictPage(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByTestId('large-verdict-change'));
    await expect(canvas.getByTestId('large-verdict-editor')).toBeVisible();
  },
};
