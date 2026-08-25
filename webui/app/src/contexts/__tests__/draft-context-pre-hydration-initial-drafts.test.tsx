/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { For } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { DraftTask } from '~/lib/api';
import { DraftProvider, useDrafts } from '../DraftContext';

vi.mock('~/state/live-store', () => ({
  // Keep the client store unresolved to exercise the pre-hydration frame.
  getLiveStore: vi.fn(() => new Promise(() => {})),
}));

const persistedDraft: DraftTask = {
  id: 'draft-from-server',
  prompt: 'Persist this exact route-loaded draft before hydration',
  repo: { mode: 'none' },
  agents: [],
  runtime: { type: 'local' },
  delivery: { mode: 'patch' },
  createdAt: '2026-08-25T09:00:00.000000Z',
  updatedAt: '2026-08-25T09:01:00.000000Z',
};

const InitialDraftConsumer = () => {
  const { drafts, setInitialDrafts } = useDrafts();

  // This is the same synchronous route-data hand-off used by TaskFeed.
  setInitialDrafts([persistedDraft]);

  return (
    <section>
      <For each={drafts()}>
        {draft => <textarea data-draft-id={draft.id}>{draft.prompt}</textarea>}
      </For>
    </section>
  );
};

describe('DraftProvider pre-hydration initial draft hand-off', () => {
  afterEach(cleanup);

  it('renders the durable route-loaded draft before LiveStore can resolve', () => {
    render(() => (
      <DraftProvider>
        <InitialDraftConsumer />
      </DraftProvider>
    ));

    expect(
      screen.getByDisplayValue('Persist this exact route-loaded draft before hydration'),
    ).toHaveAttribute('data-draft-id', 'draft-from-server');
    expect(document.querySelector('[data-draft-id="local-draft-new"]')).toBeNull();
  });
});
