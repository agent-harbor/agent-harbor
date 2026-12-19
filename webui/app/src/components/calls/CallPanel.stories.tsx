/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call panel and the call bar (WebUI-PRD.md WCALL-AREQ4) in each call
 * state, fed from the call's stand-in (stand-ins/calls.ts; never the network,
 * never a microphone): a call in progress with the assistant's finding and a
 * decision, connecting, each of Voice-Channel.md's other states (you're
 * speaking, thinking, speaking, interrupted, reconnecting, error), the timings
 * shown, a muted microphone, ended by a hang-up, a hang-up that failed, the
 * verdict after the call (being written, to confirm, low confidence, recorded
 * as decided; WCALL-AREQ5), Show on… with two open screens and with none
 * (WCALL-AREQ9), and the call bar.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { createCallVM, type CallState } from '~/lib/voice/calls/call';
import { createCallActivation } from '~/lib/voice/calls/activation';
import {
  STORY_ANSWERED_AT,
  STORY_CALL_EVENTS,
  createStandInCall,
  type StandInCallOptions,
} from '~/stand-ins/calls';
import { CallBar, CallPanel, type CallMicrophoneState, type CallShowOn } from './CallPanel';

const meta: Meta<typeof CallPanel> = {
  title: 'Calls/Call panel',
  component: CallPanel,
  parameters: { layout: 'fullscreen' },
};
export default meta;

type Story = StoryObj<typeof CallPanel>;

const BRIEF =
  'The fes-m13 landing failed twice on the same browser test. The session can retry once more or hold the branch until the test is fixed.';
const FACTS = ['fes-m13', 'upload_dialog.spec.ts', 'dev'];

function panel(
  options: StandInCallOptions = {},
  view: { microphone?: CallMicrophoneState; showTimings?: boolean; showOn?: CallShowOn } = {},
) {
  const call = createStandInCall(options);
  const vm = createCallVM(call.services, {
    callId: 'call-request-1',
    title: 'The fes-m13 landing failed twice',
    answeredAt: STORY_ANSWERED_AT,
  });
  return (
    <div class="h-[640px] w-[380px] border border-default">
      <CallPanel
        vm={vm}
        brief={BRIEF}
        facts={FACTS}
        microphone={view.microphone}
        showTimings={view.showTimings}
        showOn={view.showOn}
        onCollapse={() => {}}
      />
    </div>
  );
}

/** A call in progress: the transcript, the assistant's finding apart from it, a decision. */
export const InProgress: Story = {
  render: () => panel(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByTestId('call-state')).toHaveTextContent('Listening · 4:07');
    await expect(canvas.getAllByTestId('call-transcript-line')).toHaveLength(3);
    await expect(canvas.getByTestId('call-assistant-row')).toHaveTextContent('Found (6.8 s)');
    await expect(canvas.getByTestId('call-decision')).toHaveTextContent('Hold the branch');
    await expect(canvas.queryByTestId('call-timings')).toBeNull();
  },
};

/** Just answered: connecting, nothing said yet. */
export const Connecting: Story = {
  render: () => panel({ events: [], elapsedSecs: 0 }),
};

/** The call in one of Voice-Channel.md's states, after the in-progress call's frames. */
function inState(state: CallState, label: string): Story {
  return {
    render: () => panel({ events: [...STORY_CALL_EVENTS, { event: 'state', state }] }),
    play: async ({ canvasElement }) => {
      await expect(within(canvasElement).getByTestId('call-state')).toHaveTextContent(
        new RegExp(`^${label}`),
      );
    },
  };
}

/** The user is speaking. */
export const UserSpeaking: Story = inState('user_speaking', "You're speaking");
/** The turn is being answered. */
export const Thinking: Story = inState('thinking', 'Thinking');
/** The talker is speaking. */
export const Speaking: Story = inState('speaking', 'Speaking');
/** The user cut the talker off. */
export const Interrupted: Story = inState('interrupted', 'Interrupted');
/** The call's connection is being made again. */
export const Reconnecting: Story = inState('reconnecting', 'Reconnecting');
/** The call failed. */
export const Errored: Story = inState('error', 'Error');

/** Settings → Calls → Show call timings: the per-turn latencies, the prepared opening's first audio. */
export const WithTimings: Story = {
  render: () => panel({}, { showTimings: true }),
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByTestId('call-timings')).toHaveTextContent(
      'first audio: 0.42 s (prepared)',
    );
  },
};

/** Show on… (WCALL-AREQ9) opened: the user's two other open screens. */
export const ShowOnTwoScreens: Story = {
  render: () =>
    panel(
      {},
      {
        showOn: {
          targets: async () => [
            { id: 'tv-1', label: 'Living room TV' },
            { id: 'desk', label: 'Desk' },
          ],
          show: async () => undefined,
        },
      },
    ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByTestId('call-show-on'));
    await expect(await canvas.findAllByTestId('call-show-on-target')).toHaveLength(2);
  },
};

/** Show on… opened with no other screen open. */
export const ShowOnNoOtherScreen: Story = {
  render: () => panel({}, { showOn: { targets: async () => [], show: async () => undefined } }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByTestId('call-show-on'));
    await expect(await canvas.findByTestId('call-show-on-empty')).toHaveTextContent(
      'No other screen is open',
    );
  },
};

/** The microphone muted: its state is always shown. */
export const MicrophoneMuted: Story = {
  render: () => panel({}, { microphone: 'muted' }),
};

const ENDED = { event: 'ended', reason: 'user_requested' } as const;
const VERDICT_TEXT =
  'The question: retry the fes-m13 landing, or hold the branch?\n\nThe decision: hold the branch until the upload test is fixed.\nThe reason: it failed the same way twice.\nFollow-up: the session files the test fix.';

/** After the call (WCALL-AREQ5): the verdict being written. */
export const VerdictWriting: Story = {
  render: () => panel({ events: [...STORY_CALL_EVENTS, ENDED] }),
  play: async ({ canvasElement }) => {
    await expect(within(canvasElement).getByTestId('call-verdict-writing')).toHaveTextContent(
      'Writing the verdict…',
    );
  },
};

/** The verdict to review: Confirm hands it to the Manager, Edit confirms an edited text, Discard relays nothing. */
export const VerdictToConfirm: Story = {
  render: () =>
    panel({
      events: [
        ...STORY_CALL_EVENTS,
        ENDED,
        { event: 'verdict', n: 1, state: 'to_confirm', text: VERDICT_TEXT, confidence: 'medium' },
      ],
    }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByTestId('call-verdict-text')).toHaveTextContent('hold the branch');
    await userEvent.click(canvas.getByTestId('call-verdict-confirm'));
    await expect(await canvas.findByTestId('call-verdict-state')).toHaveTextContent('Confirmed');
  },
};

/** A low confidence is shown first, and marked. */
export const VerdictLowConfidence: Story = {
  render: () =>
    panel({
      events: [
        ...STORY_CALL_EVENTS,
        ENDED,
        { event: 'verdict', n: 1, state: 'to_confirm', text: VERDICT_TEXT, confidence: 'low' },
      ],
    }),
};

/** A decision the user delegated: recorded as decided, without Confirm. */
export const VerdictRecordedAsDecided: Story = {
  render: () =>
    panel({
      events: [
        ...STORY_CALL_EVENTS,
        ENDED,
        { event: 'verdict', n: 1, state: 'delegated', text: VERDICT_TEXT },
      ],
    }),
};

/** Hang up: the call ends, and the panel says why. */
export const HungUp: Story = {
  render: () => panel(),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByTestId('call-hang-up'));
    await expect(await canvas.findByTestId('call-ended')).toHaveTextContent('You hung up.');
    await expect(canvas.getByTestId('call-hang-up')).toBeDisabled();
  },
};

/** A hang-up the hub did not take: the call goes on, and the panel says so. */
export const HangUpFailed: Story = {
  render: () => panel({ hangUpFails: true }),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByTestId('call-hang-up'));
    await expect(await canvas.findByTestId('call-hang-up-error')).toBeVisible();
    await expect(canvas.queryByTestId('call-ended')).toBeNull();
  },
};

/** The call bar: the panel collapsed into a row of the shell's bottom band. */
export const Bar: StoryObj<typeof CallBar> = {
  render: () => {
    const call = createStandInCall();
    const vm = createCallVM(call.services, {
      callId: 'call-request-1',
      title: 'The fes-m13 landing failed twice',
      answeredAt: STORY_ANSWERED_AT,
    });
    return (
      <div class="flex h-[200px] flex-col justify-end bg-surface-page">
        <CallBar vm={vm} onOpen={() => {}} />
      </div>
    );
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await expect(canvas.getByTestId('call-bar-elapsed')).toHaveTextContent('4:07');
    await expect(canvas.getByTestId('call-bar-state')).toHaveTextContent('Listening');
  },
};

/** The activation mode, set to click to talk: the Talk control (WCALL-AREQ4). */
export const ClickToTalk: Story = {
  render: () => {
    const call = createStandInCall();
    const vm = createCallVM(call.services, {
      callId: 'call-request-1',
      title: 'The fes-m13 landing failed twice',
      answeredAt: STORY_ANSWERED_AT,
    });
    const activation = createCallActivation({ mute: () => {}, unmute: () => {} }, undefined);
    activation.setMode('click');
    return (
      <div class="h-[640px] w-[380px] border border-default">
        <CallPanel vm={vm} brief={BRIEF} facts={FACTS} activation={activation} />
      </div>
    );
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(canvas.getByTestId('call-talk'));
    await expect(canvas.getByTestId('call-talk')).toHaveAttribute('aria-pressed', 'true');
  },
};
