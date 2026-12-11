/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AQA-AREQ4 (specs/Agent-Question-Automation.md): the browser recreates every
 * prompt a terminal agent shows, from the one `agent_question` shape, and can
 * submit any of its options, a safety prompt's approving one included. One
 * card draws every kind: AgentQuestionCard.
 *
 * The prompts are the captured ones of the stand-in (stand-ins/agent-prompts.ts),
 * so what is asserted here is what the agents really showed.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AnswerNotAcceptedError, type AgentQuestionAnswer } from '@agent-harbor/rest-client';
import {
  AgentQuestionCard,
  type AgentQuestionCardProps,
} from '@agent-harbor/webui-shared/components/task-details/cards/AgentQuestionCard';

import { capturedPrompt, type CapturedPrompt } from '../../../../stand-ins/agent-prompts';

afterEach(() => cleanup());

function props(
  captured: CapturedPrompt,
  onSubmit?: (answer: AgentQuestionAnswer) => void | Promise<void>,
): AgentQuestionCardProps {
  const { event } = captured;
  const p: AgentQuestionCardProps = {
    request: event.request,
    kind: event.kind,
    prompt: event.prompt,
    options: event.options,
    timestamp: '10:00',
  };
  if (event.promptKind) p.promptKind = event.promptKind;
  if (event.title) p.title = event.title;
  if (event.detail) p.detail = event.detail;
  if (event.command) p.command = event.command;
  if (event.danger) p.danger = event.danger;
  if (event.autoAnswer) p.autoAnswer = event.autoAnswer;
  if (event.step) p.step = event.step;
  if (onSubmit) p.onSubmit = onSubmit;
  return p;
}

const optionLabels = () =>
  screen.getAllByTestId('agent-question-option-label').map(el => el.textContent?.trim());

describe('a question, drawn as the agent drew it', () => {
  it('shows every option with its description, in the agent’s order and wording', () => {
    const captured = capturedPrompt('claude-question-multi');
    render(() => <AgentQuestionCard {...props(captured, vi.fn())} />);
    expect(optionLabels()).toEqual(captured.event.options.map(o => o.label));
    for (const option of captured.event.options) {
      if (option.description) expect(screen.getByText(option.description)).toBeTruthy();
    }
    expect(screen.getByTestId('agent-question-title').textContent).toBe(captured.event.title);
  });

  it('shows the step of a questionnaire', () => {
    const captured = capturedPrompt('zcode-question-single');
    render(() => <AgentQuestionCard {...props(captured, vi.fn())} />);
    expect(screen.getByTestId('agent-question-step').textContent).toBe('Question 1 of 1');
  });

  it('shows the preview of the option that has one', () => {
    const captured = capturedPrompt('claude-question-preview');
    render(() => <AgentQuestionCard {...props(captured, vi.fn())} />);
    const preview = captured.event.options.find(o => o.preview)?.preview ?? '';
    expect(screen.getByTestId('agent-question-preview').textContent).toContain(preview.trim());
  });

  it('answers by option id', async () => {
    const captured = capturedPrompt('zcode-question-single');
    const onSubmit = vi.fn();
    render(() => <AgentQuestionCard {...props(captured, onSubmit)} />);
    const amber = captured.event.options[1]!;
    fireEvent.click(screen.getByRole('radio', { name: new RegExp(amber.label) }));
    fireEvent.click(screen.getByTestId('agent-question-submit'));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledWith({ optionIds: [amber.id] }));
  });

  it('takes typed text for the agent’s free-text option', async () => {
    const captured = capturedPrompt('zcode-question-single');
    const onSubmit = vi.fn();
    render(() => <AgentQuestionCard {...props(captured, onSubmit)} />);
    const other = captured.event.options.find(o => o.freeText)!;
    fireEvent.click(screen.getByRole('radio', { name: new RegExp(other.label) }));
    const field = screen.getByTestId('agent-question-free-text') as HTMLTextAreaElement;
    fireEvent.input(field, { target: { value: 'Violet' } });
    fireEvent.click(screen.getByTestId('agent-question-submit'));
    await waitFor(() =>
      expect(onSubmit).toHaveBeenCalledWith({ optionIds: [other.id], text: 'Violet' }),
    );
  });
});

describe('a permission prompt', () => {
  it('offers the agent’s own options, not a generic Approve / Reject', () => {
    const captured = capturedPrompt('amp-permission');
    render(() => <AgentQuestionCard {...props(captured, vi.fn())} />);
    expect(optionLabels()).toEqual(captured.event.options.map(o => o.label));
    expect(screen.queryByTestId('agent-question-approve')).toBeNull();
    expect(screen.getByTestId('agent-question-command').textContent).toContain(
      captured.event.command,
    );
  });

  it('submits any option, an allowing one included, in one action', async () => {
    const captured = capturedPrompt('amp-permission');
    const onSubmit = vi.fn();
    render(() => <AgentQuestionCard {...props(captured, onSubmit)} />);
    const always = captured.event.options.find(o => o.permission === 'allow_always')!;
    fireEvent.click(screen.getByRole('button', { name: always.label }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledWith({ optionIds: [always.id] }));
  });
});

describe('a safety prompt', () => {
  it('names the danger and shows the exact command', () => {
    const captured = capturedPrompt('claude-safety');
    render(() => <AgentQuestionCard {...props(captured, vi.fn())} />);
    expect(screen.getByTestId('agent-question-danger').textContent).toContain(
      captured.event.danger!.reason,
    );
    expect(screen.getByTestId('agent-question-command').textContent).toContain(
      captured.event.command,
    );
  });

  it('refuses in one action', async () => {
    const captured = capturedPrompt('claude-safety');
    const onSubmit = vi.fn();
    render(() => <AgentQuestionCard {...props(captured, onSubmit)} />);
    const no = captured.event.options.find(o => o.permission === 'reject_once')!;
    fireEvent.click(screen.getByRole('button', { name: no.label }));
    await waitFor(() => expect(onSubmit).toHaveBeenCalledWith({ optionIds: [no.id] }));
  });

  it('approves only after a second, deliberate action that shows the command again', async () => {
    const captured = capturedPrompt('claude-safety');
    const onSubmit = vi.fn();
    render(() => <AgentQuestionCard {...props(captured, onSubmit)} />);
    const yes = captured.event.options.find(o => o.permission === 'allow_once')!;
    fireEvent.click(screen.getByRole('button', { name: yes.label }));
    expect(onSubmit).not.toHaveBeenCalled();
    const confirm = screen.getByTestId('agent-question-approve-confirm');
    expect(within(confirm).getByTestId('agent-question-approve-command').textContent).toContain(
      captured.event.command,
    );
    // The armed step does not put focus on the approving button.
    const run = within(confirm).getByRole('button', { name: /run it/i });
    await waitFor(() => expect(document.activeElement?.textContent).toMatch(/keep it stopped/i));
    expect(document.activeElement).not.toBe(run);
    fireEvent.click(run);
    await waitFor(() => expect(onSubmit).toHaveBeenCalledWith({ optionIds: [yes.id] }));
  });

  it('can be disarmed without answering', () => {
    const captured = capturedPrompt('claude-safety');
    const onSubmit = vi.fn();
    render(() => <AgentQuestionCard {...props(captured, onSubmit)} />);
    const yes = captured.event.options.find(o => o.permission === 'allow_once')!;
    fireEvent.click(screen.getByRole('button', { name: yes.label }));
    fireEvent.click(screen.getByRole('button', { name: /keep it stopped/i }));
    expect(screen.queryByTestId('agent-question-approve-confirm')).toBeNull();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it('reads a safety prompt the recorder parked before AQA-AREQ4 the same way', () => {
    // As the claude_code_session_tools recording carries it: no promptKind,
    // no command field, the command after a blank line, bare Yes / No.
    render(() => (
      <AgentQuestionCard
        request="fixture:safety-prompt:6"
        kind="confirmation"
        prompt={
          'Dangerous rmdir operation on statically-unresolvable target: /w/build/stale/*\n\nrmdir -p build/stale/*'
        }
        options={[{ label: 'Yes' }, { label: 'No' }]}
        timestamp="10:00"
        onSubmit={vi.fn()}
      />
    ));
    expect(screen.getByTestId('agent-question-danger').textContent).toContain(
      'Dangerous rmdir operation',
    );
    expect(screen.getByTestId('agent-question-command').textContent).toContain(
      'rmdir -p build/stale/*',
    );
    fireEvent.click(screen.getByRole('button', { name: 'Yes' }));
    expect(screen.getByTestId('agent-question-approve-confirm')).toBeTruthy();
  });

  it('says when the agent will answer by itself', () => {
    const captured = capturedPrompt('claude-safety');
    render(() => <AgentQuestionCard {...props(captured, vi.fn())} />);
    expect(screen.getByTestId('agent-question-auto-answer').textContent).toMatch(/No/);
  });
});

describe('a delivery that failed is never shown as success', () => {
  it('keeps the card open and shows the server’s message', async () => {
    const captured = capturedPrompt('amp-permission');
    const onSubmit = vi.fn(async () => {
      throw new AnswerNotAcceptedError('The recorder could not take it.', 'no_recorder', {});
    });
    render(() => <AgentQuestionCard {...props(captured, onSubmit)} />);
    fireEvent.click(screen.getByRole('button', { name: captured.event.options[0]!.label }));
    expect((await screen.findByRole('alert')).textContent).toContain(
      'The recorder could not take it.',
    );
    expect(screen.queryByText(/answer sent/i)).toBeNull();
    expect(screen.getByRole('button', { name: captured.event.options[0]!.label })).toBeTruthy();
  });

  it('closes the input when the question is no longer held', async () => {
    const captured = capturedPrompt('amp-permission');
    const onSubmit = vi.fn(async () => {
      throw new AnswerNotAcceptedError(
        'This question is not waiting for an answer any more.',
        'question_not_held',
        {},
      );
    });
    render(() => <AgentQuestionCard {...props(captured, onSubmit)} />);
    fireEvent.click(screen.getByRole('button', { name: captured.event.options[0]!.label }));
    expect((await screen.findByRole('alert')).textContent).toContain('not waiting');
    expect(screen.queryByRole('button', { name: captured.event.options[0]!.label })).toBeNull();
  });

  it('says “sent”, not “answered”, until the agent confirms', async () => {
    const captured = capturedPrompt('amp-permission');
    render(() => <AgentQuestionCard {...props(captured, vi.fn())} />);
    fireEvent.click(screen.getByRole('button', { name: captured.event.options[1]!.label }));
    expect(await screen.findByText(/answer sent; waiting for the agent/i)).toBeTruthy();
    expect(screen.queryByTestId('agent-question-answered')).toBeNull();
  });
});
