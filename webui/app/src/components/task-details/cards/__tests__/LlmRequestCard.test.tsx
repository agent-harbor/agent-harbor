/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feed's LLM-request card links to the RAW LLM view at its call
 * (specs/LLM-Traffic-Visualizer.md LTV-AREQ7).
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { LlmRequestCard } from '@agent-harbor/webui-shared/components/task-details/cards/LlmRequestCard';

const props = {
  model: 'claude-sonnet-4-5',
  messageCount: 3,
  responseSummary: 'Ran the tests.',
  hasToolCalls: true,
  inputTokens: 1200,
  outputTokens: 80,
  timestamp: '10:30:00',
};

afterEach(() => cleanup());

describe('the LLM-request card (LTV-AREQ7)', () => {
  it('opens RAW LLM at its call without opening its dialog', () => {
    const open = vi.fn();
    render(() => <LlmRequestCard {...props} isSessionTied onOpenInRawLlm={open} />);
    fireEvent.click(screen.getByTestId('llm-request-open-raw-llm'));
    expect(open).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('offers it on an auxiliary call too, and not without a host', () => {
    const open = vi.fn();
    render(() => <LlmRequestCard {...props} isSessionTied={false} onOpenInRawLlm={open} />);
    fireEvent.click(screen.getByTestId('llm-request-open-raw-llm'));
    expect(open).toHaveBeenCalledTimes(1);
    cleanup();
    render(() => <LlmRequestCard {...props} isSessionTied />);
    expect(screen.queryByTestId('llm-request-open-raw-llm')).toBeNull();
  });
});
