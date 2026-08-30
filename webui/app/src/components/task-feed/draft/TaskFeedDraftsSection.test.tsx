/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { DraftTask } from '../../../lib/api';
import { TaskFeedDraftsSection } from './TaskFeedDraftsSection';

const draftContext = vi.hoisted(() => ({
  drafts: (() => []) as () => DraftTask[],
}));

vi.mock('../../../contexts/DraftContext', () => ({
  useDrafts: () => ({ drafts: draftContext.drafts }),
}));

// Keep this test focused on the list boundary: the browser regression exercises
// the real connected card and TomSelect widget. This child records reactive prop
// delivery while giving every durable draft a directly comparable DOM node.
vi.mock('./DraftTaskCard', () => ({
  DraftTaskCard: (props: { draft: DraftTask }) => (
    <article data-testid={`draft-card-${props.draft.id}`} data-updated-at={props.draft.updatedAt}>
      {props.draft.prompt}
    </article>
  ),
}));

const makeDraft = (id: string, prompt: string, updatedAt: string): DraftTask => ({
  id,
  prompt,
  repo: { mode: 'none' },
  agents: [],
  runtime: { type: 'local' },
  delivery: { mode: 'patch' },
  createdAt: '2026-08-30T00:00:00.000Z',
  updatedAt,
});

describe('TaskFeedDraftsSection durable identity', () => {
  afterEach(() => cleanup());

  it('preserves same-ID card nodes while values, membership, and ordering change', () => {
    const draftA = makeDraft('a', 'A original', '2026-08-30T00:00:01.000Z');
    const draftB = makeDraft('b', 'B original', '2026-08-30T00:00:02.000Z');
    const draftC = makeDraft('c', 'C original', '2026-08-30T00:00:03.000Z');
    const [drafts, setDrafts] = createSignal([draftA, draftB, draftC]);
    draftContext.drafts = drafts;

    const { container } = render(() => (
      <TaskFeedDraftsSection availableModels={['Codex latest']} />
    ));

    const originalA = screen.getByTestId('draft-card-a');
    const removedB = screen.getByTestId('draft-card-b');
    const originalC = screen.getByTestId('draft-card-c');

    setDrafts([
      { ...draftC, prompt: 'C refreshed', updatedAt: '2026-08-30T00:01:03.000Z' },
      { ...draftA, prompt: 'A refreshed', updatedAt: '2026-08-30T00:01:01.000Z' },
      makeDraft('d', 'D added', '2026-08-30T00:01:04.000Z'),
    ]);

    const renderedIds = Array.from(container.querySelectorAll<HTMLElement>('article')).map(
      element => element.dataset['testid'],
    );
    expect(renderedIds).toEqual(['draft-card-c', 'draft-card-a', 'draft-card-d']);

    expect(screen.getByTestId('draft-card-c')).toBe(originalC);
    expect(screen.getByTestId('draft-card-a')).toBe(originalA);
    expect(screen.getByTestId('draft-card-c')).toHaveTextContent('C refreshed');
    expect(screen.getByTestId('draft-card-a')).toHaveTextContent('A refreshed');
    expect(screen.getByTestId('draft-card-c')).toHaveAttribute(
      'data-updated-at',
      '2026-08-30T00:01:03.000Z',
    );
    expect(removedB.isConnected).toBe(false);
    expect(screen.queryByTestId('draft-card-b')).not.toBeInTheDocument();
    expect(screen.getByTestId('draft-card-d')).toHaveTextContent('D added');
  });
});
