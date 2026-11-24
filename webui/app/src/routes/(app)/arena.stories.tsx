/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Arena Chat/Research page.
 *
 * Each story renders the production ArenaPageView in one visual state, at
 * the page's full height (ARENA §8: no story-only copy of the page).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type {
  ArenaCategory,
  ArenaBattleResult,
  ThinkingLevel,
  ArenaMode,
} from '@agent-harbor/rest-client';
import { AppPageFrame } from '../../stories/app-page-frame';
import { StorybookProviders } from '../../stories/MockProviders';
import { ArenaPageView, type BattlePhase } from '../../pages/arena/ArenaPageView';

interface ArenaStoryProps {
  category: ArenaCategory;
  thinkingLevel: ThinkingLevel;
  mode: ArenaMode;
  prompt: string;
  phase: BattlePhase;
  responseA?: string;
  responseB?: string;
  result?: ArenaBattleResult;
  revealedModelA?: string;
  revealedModelB?: string;
  eloChangeA?: number;
  eloChangeB?: number;
}

const noop = () => {};

/** The page View with the story's state, in the app frame with the Navbar, as routes/(app).tsx renders it. */
function ArenaStory(props: ArenaStoryProps) {
  return (
    <StorybookProviders>
      <AppPageFrame>
        <ArenaPageView
          category={props.category}
          mode={props.mode}
          thinkingLevel={props.thinkingLevel}
          prompt={props.prompt}
          battle={{
            phase: props.phase,
            prompt: props.prompt,
            responseA: props.responseA ?? '',
            responseB: props.responseB ?? '',
            ...(props.result ? { result: props.result } : {}),
            ...(props.revealedModelA ? { revealedModelA: props.revealedModelA } : {}),
            ...(props.revealedModelB ? { revealedModelB: props.revealedModelB } : {}),
            ...(props.eloChangeA !== undefined ? { eloChangeA: props.eloChangeA } : {}),
            ...(props.eloChangeB !== undefined ? { eloChangeB: props.eloChangeB } : {}),
          }}
          onCategoryChange={noop}
          onModeChange={noop}
          onThinkingLevelChange={noop}
          onPromptInput={noop}
          onBattle={noop}
          onVote={noop}
          onNewBattle={noop}
        />
      </AppPageFrame>
    </StorybookProviders>
  );
}

// =============================================================================
// Stories
// =============================================================================

const meta = {
  title: 'Pages/Arena',
  component: ArenaStory,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof ArenaStory>;

export default meta;
type Story = StoryObj<typeof meta>;

export const EmptyState: Story = {
  args: {
    category: 'chat',
    thinkingLevel: 'instant',
    mode: 'balanced',
    prompt: '',
    phase: 'idle',
  },
};

export const BattleInProgress: Story = {
  args: {
    category: 'chat',
    thinkingLevel: 'think',
    mode: 'balanced',
    prompt: 'Explain the difference between TCP and UDP, and when you would choose each one.',
    phase: 'streaming',
  },
};

export const BattleComplete: Story = {
  args: {
    category: 'chat',
    thinkingLevel: 'think',
    mode: 'balanced',
    prompt: 'Explain the difference between TCP and UDP, and when you would choose each one.',
    phase: 'voting',
    responseA:
      'TCP (Transmission Control Protocol) is a connection-oriented protocol that ensures reliable, ordered delivery of data. It establishes a connection via a three-way handshake before transmitting data and includes mechanisms for error detection, retransmission, and flow control.\n\nUDP (User Datagram Protocol) is connectionless and provides no guarantees about delivery order or reliability. It sends datagrams without establishing a connection first.\n\nChoose TCP when you need reliability: web browsing (HTTP/HTTPS), email (SMTP), file transfers (FTP). Choose UDP when speed matters more than reliability: video streaming, online gaming, DNS queries, VoIP.',
    responseB:
      'TCP and UDP are both transport layer protocols but serve different purposes:\n\n**TCP** provides reliable, ordered data delivery with congestion control. Think of it like registered mail — you get confirmation of delivery. The tradeoff is higher latency due to connection setup and acknowledgment overhead.\n\n**UDP** is a fire-and-forget protocol. It is faster because it skips connection establishment and does not wait for acknowledgments. However, packets can arrive out of order, be duplicated, or get lost entirely.\n\n**When to use TCP:** Any application requiring data integrity — web pages, APIs, database connections, file downloads.\n\n**When to use UDP:** Real-time applications where a dropped packet is better than a delayed one — live video, gaming, IoT sensor data.',
  },
};

export const AfterVote: Story = {
  args: {
    category: 'chat',
    thinkingLevel: 'think',
    mode: 'balanced',
    prompt: 'Explain the difference between TCP and UDP, and when you would choose each one.',
    phase: 'revealed',
    responseA:
      'TCP (Transmission Control Protocol) is a connection-oriented protocol that ensures reliable, ordered delivery of data...',
    responseB: 'TCP and UDP are both transport layer protocols but serve different purposes...',
    result: 'model_b',
    revealedModelA: 'GPT-5.2',
    revealedModelB: 'Claude Opus 4.6',
    eloChangeA: -12,
    eloChangeB: 12,
  },
};

export const DeepThinkingMode: Story = {
  args: {
    category: 'deep-thinking',
    thinkingLevel: 'deep-think',
    mode: 'high-effort',
    prompt:
      'Prove that there are infinitely many primes of the form 4k+3. Provide a rigorous proof and discuss the limitations of the approach.',
    phase: 'voting',
    responseA:
      'Proof by contradiction. Suppose there are finitely many primes of the form 4k+3, say p1, p2, ..., pn. Consider N = 4 * p1 * p2 * ... * pn - 1. Note that N is of the form 4k+3...',
    responseB:
      "We prove this using a variation of Euclid's argument. Assume for contradiction that the set S = {p1, ..., pn} contains all primes congruent to 3 (mod 4). Construct M = 4 * (product of all pi) - 1...",
  },
};
