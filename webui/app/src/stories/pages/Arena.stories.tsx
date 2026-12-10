/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Arena page stories (specs/WebUI-Testing-Architecture.md, WTA-AREQ5): every
 * story renders the production ArenaPageView driven by the production
 * createArenaPageVM over the stand-in battle (`stand-ins/arena.ts`: both
 * answers at once, a vote reveals the models), in the app frame. A story is
 * an initial state; from the empty state, typing a prompt and starting a
 * battle runs it through the stand-in.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { ArenaPageView } from '../../pages/arena/ArenaPageView';
import { createArenaPageVM, type ArenaPageOptions } from '../../pages/arena/arena-page-vm';
import { standInServices } from '../../stand-ins';
import {
  TCP_UDP_ANSWER_A,
  TCP_UDP_ANSWER_B,
  TCP_UDP_PROMPT,
  createStandInArenaServices,
} from '../../stand-ins/arena';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';

/** The page over the stand-in, in the app frame, as routes/(app).tsx renders it. */
function page(options: ArenaPageOptions) {
  const vm = createArenaPageVM(standInServices(createStandInArenaServices()), options);
  return (
    <StorybookProviders>
      <AppPageFrame title="Arena">
        <ArenaPageView {...vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Arena',
  component: ArenaPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof ArenaPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

const PRIMES_PROMPT =
  'Prove that there are infinitely many primes of the form 4k+3. Provide a rigorous proof and discuss the limitations of the approach.';

export const EmptyState: Story = {
  render: () => page({ category: 'chat', thinkingLevel: 'instant', mode: 'balanced' }),
};

export const BattleInProgress: Story = {
  render: () =>
    page({
      category: 'chat',
      thinkingLevel: 'think',
      mode: 'balanced',
      battle: { phase: 'streaming', prompt: TCP_UDP_PROMPT, responseA: '', responseB: '' },
    }),
};

export const BattleComplete: Story = {
  render: () =>
    page({
      category: 'chat',
      thinkingLevel: 'think',
      mode: 'balanced',
      battle: {
        phase: 'voting',
        prompt: TCP_UDP_PROMPT,
        responseA: TCP_UDP_ANSWER_A,
        responseB: TCP_UDP_ANSWER_B,
      },
    }),
};

export const AfterVote: Story = {
  render: () =>
    page({
      category: 'chat',
      thinkingLevel: 'think',
      mode: 'balanced',
      battle: {
        phase: 'revealed',
        prompt: TCP_UDP_PROMPT,
        responseA: TCP_UDP_ANSWER_A,
        responseB: TCP_UDP_ANSWER_B,
        result: 'model_b',
        revealedModelA: 'GPT-5.2',
        revealedModelB: 'Claude Opus 4.6',
        eloChangeA: -12,
        eloChangeB: 12,
      },
    }),
};

export const DeepThinkingMode: Story = {
  render: () =>
    page({
      category: 'deep-thinking',
      thinkingLevel: 'deep-think',
      mode: 'high-effort',
      battle: {
        phase: 'voting',
        prompt: PRIMES_PROMPT,
        responseA:
          'Proof by contradiction. Suppose there are finitely many primes of the form 4k+3, say p1, p2, ..., pn. Consider N = 4 * p1 * p2 * ... * pn - 1. Note that N is of the form 4k+3...',
        responseB:
          "We prove this using a variation of Euclid's argument. Assume for contradiction that the set S = {p1, ..., pn} contains all primes congruent to 3 (mod 4). Construct M = 4 * (product of all pi) - 1...",
      },
    }),
};

/** A battle streaming: one answer done, the other still being written. */
export const StreamingPartial: Story = {
  render: () =>
    page({
      category: 'chat',
      thinkingLevel: 'think',
      mode: 'balanced',
      battle: {
        phase: 'streaming',
        prompt: TCP_UDP_PROMPT,
        responseA: TCP_UDP_ANSWER_A,
        responseB: TCP_UDP_ANSWER_B.slice(0, 260),
      },
    }),
};

const RETRY_CODE = [
  '```rust',
  'async fn send_with_retry(socket: &UdpSocket, packet: &[u8]) -> io::Result<()> {',
  '    for attempt in 0..5 {',
  '        socket.send(packet).await?;',
  '        if wait_for_ack(socket, Duration::from_millis(200 << attempt)).await? {',
  '            return Ok(());',
  '        }',
  '    }',
  '    Err(io::Error::new(io::ErrorKind::TimedOut, "no ack after 5 attempts"))',
  '}',
  '```',
].join('\n');

/** Both answers longer than the viewport, with code blocks: each pane scrolls. */
export const LongAnswers: Story = {
  render: () =>
    page({
      category: 'coding',
      thinkingLevel: 'think',
      mode: 'balanced',
      battle: {
        phase: 'voting',
        prompt: `${TCP_UDP_PROMPT} Show how to add reliability on top of UDP.`,
        responseA: [TCP_UDP_ANSWER_A, RETRY_CODE, TCP_UDP_ANSWER_A, TCP_UDP_ANSWER_B].join('\n\n'),
        responseB: [TCP_UDP_ANSWER_B, RETRY_CODE, TCP_UDP_ANSWER_B, RETRY_CODE].join('\n\n'),
      },
    }),
};

/**
 * A battle in which one side failed: that side says why in its pane, the
 * other keeps its answer, and New battle and Retry replace the vote
 * (ArenaMode.md § When an answer does not complete, ARENA-7).
 */
export const OneSideFailed: Story = {
  render: () =>
    page({
      category: 'chat',
      thinkingLevel: 'think',
      mode: 'balanced',
      battle: {
        phase: 'ended',
        prompt: TCP_UDP_PROMPT,
        responseA: '',
        responseB: TCP_UDP_ANSWER_B,
        endA: {
          kind: 'failed',
          reason: 'The provider returned an error (503 Service Unavailable).',
        },
        endB: { kind: 'completed' },
      },
    }),
};

/** A battle whose sides both timed out: no vote, New battle and Retry. */
export const TimedOut: Story = {
  render: () =>
    page({
      category: 'chat',
      thinkingLevel: 'think',
      mode: 'balanced',
      battle: {
        phase: 'ended',
        prompt: TCP_UDP_PROMPT,
        responseA: '',
        responseB: '',
        endA: { kind: 'timed-out' },
        endB: { kind: 'timed-out' },
      },
    }),
};

/** A battle the user cancelled while it streamed: New battle only, no Retry. */
export const Cancelled: Story = {
  render: () =>
    page({
      category: 'chat',
      thinkingLevel: 'think',
      mode: 'balanced',
      battle: {
        phase: 'ended',
        prompt: TCP_UDP_PROMPT,
        responseA: '',
        responseB: '',
        endA: { kind: 'cancelled' },
        endB: { kind: 'cancelled' },
      },
    }),
};
