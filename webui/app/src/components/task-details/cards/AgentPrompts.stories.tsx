/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The one prompt card over every captured agent prompt (AQA-AREQ4;
 * specs/Agent-Prompt-Parity.md § "Captured fixtures"). One story per agent and
 * prompt kind with a capture: the agent's terminal frame, imported from the
 * capture itself, beside the card the browser draws from the `agent_question`
 * the recorder should emit for it. No network: the answer goes to an action.
 * Agents and kinds without a capture are listed in the last story, not drawn.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { For, type JSX } from 'solid-js';
import { fn } from 'storybook/test';

import { AgentQuestionCard } from '@agent-harbor/webui-shared/components/task-details/cards/AgentQuestionCard';
import type { AgentQuestionAnswer } from '@agent-harbor/rest-client';

import {
  PROMPT_FIXTURE_GAPS,
  capturedPrompt,
  type CapturedPrompt,
} from '../../../stand-ins/agent-prompts';

function AgentPromptParityCard(props: {
  captured: CapturedPrompt;
  onSubmit: (answer: AgentQuestionAnswer) => void;
}): JSX.Element {
  const event = () => props.captured.event;
  return (
    <div class="grid gap-4 md:grid-cols-2">
      <figure class="min-w-0">
        <figcaption class="mb-1 text-xs text-secondary">
          {props.captured.agentName} in its terminal: <code>{props.captured.fixture.path}</code>
        </figcaption>
        <pre class="overflow-x-auto rounded-lg border border-bdr bg-surface-page p-2 font-mono text-[11px] leading-4 text-primary">
          {props.captured.fixture.screen}
        </pre>
        <p class="mt-1 text-xs text-secondary">{props.captured.fixture.provenance}</p>
      </figure>
      <div class="min-w-0">
        <AgentQuestionCard
          request={event().request}
          kind={event().kind}
          prompt={event().prompt}
          options={event().options}
          timestamp="10:00"
          {...(event().promptKind ? { promptKind: event().promptKind! } : {})}
          {...(event().title ? { title: event().title! } : {})}
          {...(event().detail ? { detail: event().detail! } : {})}
          {...(event().command ? { command: event().command! } : {})}
          {...(event().danger ? { danger: event().danger! } : {})}
          {...(event().autoAnswer ? { autoAnswer: event().autoAnswer! } : {})}
          {...(event().step ? { step: event().step! } : {})}
          onSubmit={props.onSubmit}
        />
      </div>
    </div>
  );
}

const meta = {
  title: 'Task Details/Cards/Agent Prompts',
  component: AgentPromptParityCard,
  decorators: [
    (Story: () => JSX.Element) => (
      <div class="w-full max-w-[1100px] p-4 bg-surface-page">
        <Story />
      </div>
    ),
  ],
  parameters: { layout: 'fullscreen' },
  args: { onSubmit: fn() },
} satisfies Meta<typeof AgentPromptParityCard>;

export default meta;
type Story = StoryObj<typeof meta>;

const story = (key: string): Story => ({ args: { captured: capturedPrompt(key) } });

/** Claude Code 2.1.322: AskUserQuestion whose option carries a preview. */
export const ClaudeQuestionPreview = story('claude-question-preview');
/** Claude Code 2.1.322: AskUserQuestion with multiSelect, descriptions and "Type something". */
export const ClaudeQuestionMulti = story('claude-question-multi');
/** Claude Code 2.1.322: the tool-permission dialog under an `ask` rule. */
export const ClaudePermission = story('claude-permission');
/** Claude Code 2.1.300: the bypass-immune critical-path rm check, with its countdown. */
export const ClaudeSafety = story('claude-safety');
/** Codex: request_user_input as its own renderer draws it. */
export const CodexQuestion = story('codex-question');
/** ZCode 0.18.0: AskUserQuestion, single choice with Other. */
export const ZcodeQuestionSingle = story('zcode-question-single');
/** ZCode 0.18.0: AskUserQuestion, multiple choice. */
export const ZcodeQuestionMulti = story('zcode-question-multi');
/** MiniMax Code 0.7.6: ask_user, single choice. */
export const MinimaxCodeQuestionSingle = story('minimax-code-question-single');
/** MiniMax Code 0.7.6: ask_user, multiple choice. */
export const MinimaxCodeQuestionMulti = story('minimax-code-question-multi');
/** Amp: the "Approval Required" dialog. */
export const AmpPermission = story('amp-permission');
/** Cursor CLI: the "Run this command?" dialog. */
export const CursorCliPermission = story('cursor-cli-permission');

/** Every supported agent and kind without a capture: a gap, not a stand-in. */
export const FixtureGaps: Story = {
  args: { captured: capturedPrompt('claude-safety') },
  render: () => (
    <table class="w-full text-left text-xs text-primary" data-testid="agent-prompt-gaps">
      <thead class="text-secondary">
        <tr>
          <th class="py-1 pr-3 font-medium">Agent</th>
          <th class="py-1 pr-3 font-medium">Prompt kind</th>
          <th class="py-1 font-medium">Why there is no story</th>
        </tr>
      </thead>
      <tbody>
        <For each={PROMPT_FIXTURE_GAPS}>
          {gap => (
            <tr class="border-t border-bdr">
              <td class="py-1 pr-3 font-mono">{gap.agent}</td>
              <td class="py-1 pr-3">{gap.kind}</td>
              <td class="py-1 text-secondary">{gap.reason}</td>
            </tr>
          )}
        </For>
      </tbody>
    </table>
  ),
};
