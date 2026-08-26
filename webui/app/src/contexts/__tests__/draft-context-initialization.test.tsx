/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { Effect } from 'effect';
import { createEffect, createSignal, onMount } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { DraftCreate, DraftTask } from '../../lib/api';
import { DraftProvider, useDrafts } from '../DraftContext';

const mocks = vi.hoisted(() => ({
  getLiveStore: vi.fn(),
}));

vi.mock('~/state/live-store', () => ({
  getLiveStore: mocks.getLiveStore,
}));

const durableDraft: DraftTask = {
  id: 'durable-draft-before-store',
  prompt: 'Hydrate this durable draft',
  repo: { mode: 'none' },
  agents: [],
  runtime: { type: 'local' },
  delivery: { mode: 'patch' },
  createdAt: '2026-08-26T00:00:00Z',
  updatedAt: '2026-08-26T00:00:00Z',
};

const createdDraft: DraftTask = {
  ...durableDraft,
  id: 'created-after-store-resolution',
  prompt: '',
};

const refreshedDraft: DraftTask = {
  ...durableDraft,
  id: 'draft-populated-by-refresh',
  prompt: 'Loaded by the durable refresh endpoint',
};

function createMockStore() {
  let drafts: DraftTask[] = [];
  let draftsOnRefresh: DraftTask[] | undefined;
  return {
    initialize: vi.fn((data: { drafts?: DraftTask[] }) => {
      drafts = data.drafts ?? drafts;
    }),
    listDrafts: vi.fn(() => drafts),
    refreshDrafts: vi.fn(() =>
      Effect.sync(() => {
        if (draftsOnRefresh) drafts = draftsOnRefresh;
      }),
    ),
    createDraft: vi.fn((_draft: DraftCreate) => Effect.succeed(createdDraft)),
    removeDraft: vi.fn(() => Effect.succeed(undefined)),
    updateDraftLocal: vi.fn(),
    createTask: vi.fn(() => Effect.succeed({ session_ids: [] })),
    getDraft: vi.fn(() => undefined),
    setDraftsOnRefresh: (next: DraftTask[]) => {
      draftsOnRefresh = next;
    },
  };
}

function DraftInitializationProbe() {
  const { createDraft, drafts, error, requestDraftsRefresh, setInitialDrafts } = useDrafts();
  const [createdId, setCreatedId] = createSignal('');

  onMount(() => {
    setInitialDrafts([durableDraft]);
  });

  const create = async () => {
    const created = await createDraft({
      prompt: '',
      repo: { mode: 'none' },
      agents: [],
      runtime: { type: 'local' },
      delivery: { mode: 'patch' },
    });
    setCreatedId(created?.id ?? 'not-created');
  };

  return (
    <div>
      <button onClick={() => void create()}>Create persisted draft</button>
      <button onClick={requestDraftsRefresh}>Refresh persisted drafts</button>
      <span data-testid="rendered-draft-ids">
        {drafts()
          .map(draft => draft.id)
          .join(',')}
      </span>
      <span data-testid="created-draft-id">{createdId()}</span>
      <span data-testid="draft-context-error">{error() ?? ''}</span>
    </div>
  );
}

function FallbackIdentityProbe(props: { onDraft: (draft: DraftTask) => void }) {
  const { drafts } = useDrafts();

  createEffect(() => {
    props.onDraft(drafts()[0]!);
  });

  return <span data-testid="fallback-draft-id">{drafts()[0]?.id}</span>;
}

describe('DraftContext client initialization', () => {
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('retains route drafts and queues an immediate persisted action for one store', async () => {
    const store = createMockStore();
    let resolveStore!: (resolved: typeof store) => void;
    mocks.getLiveStore.mockReturnValue(
      new Promise(resolvePromise => {
        resolveStore = resolvePromise;
      }),
    );

    render(() => (
      <DraftProvider>
        <DraftInitializationProbe />
      </DraftProvider>
    ));

    await waitFor(() => {
      expect(mocks.getLiveStore).toHaveBeenCalledTimes(1);
      expect(screen.getByTestId('rendered-draft-ids')).toHaveTextContent(durableDraft.id);
    });

    fireEvent.click(screen.getByRole('button', { name: 'Create persisted draft' }));
    expect(store.createDraft).not.toHaveBeenCalled();

    resolveStore(store);

    await waitFor(() => {
      expect(screen.getByTestId('created-draft-id')).toHaveTextContent(createdDraft.id);
      expect(screen.getByTestId('rendered-draft-ids')).toHaveTextContent(durableDraft.id);
    });
    expect(mocks.getLiveStore).toHaveBeenCalledTimes(1);
    expect(store.initialize).toHaveBeenCalledWith({ drafts: [durableDraft] });
    expect(store.createDraft).toHaveBeenCalledTimes(1);
    expect(store.createDraft).toHaveBeenCalledWith({
      prompt: '',
      repo: { mode: 'none' },
      agents: [],
      runtime: { type: 'local' },
      delivery: { mode: 'patch' },
    });
    expect(screen.getByTestId('draft-context-error')).toHaveTextContent('');
  });

  it('reports an initial failed initialization without mutating a draft', async () => {
    const store = createMockStore();
    const initializationError = new Error('LiveStore unavailable during hydration');
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
    mocks.getLiveStore.mockRejectedValue(initializationError);

    render(() => (
      <DraftProvider>
        <DraftInitializationProbe />
      </DraftProvider>
    ));

    await waitFor(() => {
      expect(screen.getByTestId('draft-context-error')).toHaveTextContent(
        initializationError.message,
      );
    });

    expect(mocks.getLiveStore).toHaveBeenCalledTimes(1);
    expect(store.createDraft).not.toHaveBeenCalled();
    expect(consoleError).toHaveBeenCalledTimes(1);
    expect(consoleError).toHaveBeenCalledWith(
      '[DraftContext] LiveStore initialization failed:',
      initializationError,
    );
    consoleError.mockRestore();
  });

  it('retries a failed same-mount initialization when a later draft action succeeds', async () => {
    const store = createMockStore();
    const initializationError = new Error('LiveStore unavailable during hydration');
    const consoleError = vi.spyOn(console, 'error').mockImplementation(() => {});
    mocks.getLiveStore.mockRejectedValueOnce(initializationError).mockResolvedValue(store);

    render(() => (
      <DraftProvider>
        <DraftInitializationProbe />
      </DraftProvider>
    ));

    await waitFor(() => {
      expect(screen.getByTestId('draft-context-error')).toHaveTextContent(
        initializationError.message,
      );
      expect(mocks.getLiveStore).toHaveBeenCalledTimes(1);
    });

    fireEvent.click(screen.getByRole('button', { name: 'Create persisted draft' }));

    await waitFor(() => {
      expect(screen.getByTestId('created-draft-id')).toHaveTextContent(createdDraft.id);
      expect(screen.getByTestId('draft-context-error')).toHaveTextContent('');
    });
    expect(mocks.getLiveStore).toHaveBeenCalledTimes(2);
    expect(store.initialize).toHaveBeenCalledWith({ drafts: [durableDraft] });
    expect(store.createDraft).toHaveBeenCalledTimes(1);
    expect(consoleError).toHaveBeenCalledTimes(1);
    expect(consoleError).toHaveBeenCalledWith(
      '[DraftContext] LiveStore initialization failed:',
      initializationError,
    );
    consoleError.mockRestore();
  });

  it('reactively publishes drafts populated by a successful refresh', async () => {
    const store = createMockStore();
    mocks.getLiveStore.mockResolvedValue(store);

    render(() => (
      <DraftProvider>
        <DraftInitializationProbe />
      </DraftProvider>
    ));

    await waitFor(() => {
      expect(store.initialize).toHaveBeenCalledWith({ drafts: [durableDraft] });
      expect(screen.getByTestId('rendered-draft-ids')).toHaveTextContent(durableDraft.id);
    });

    store.setDraftsOnRefresh([refreshedDraft]);
    fireEvent.click(screen.getByRole('button', { name: 'Refresh persisted drafts' }));

    await waitFor(() => {
      expect(screen.getByTestId('rendered-draft-ids')).toHaveTextContent(refreshedDraft.id);
    });
    expect(screen.getByTestId('rendered-draft-ids')).not.toHaveTextContent(durableDraft.id);
  });

  it('keeps the synthetic draft identity stable when the client store resolves', async () => {
    const store = createMockStore();
    let resolveStore!: (resolved: typeof store) => void;
    const observedDrafts: DraftTask[] = [];
    mocks.getLiveStore.mockReturnValue(
      new Promise(resolvePromise => {
        resolveStore = resolvePromise;
      }),
    );

    render(() => (
      <DraftProvider>
        <FallbackIdentityProbe onDraft={draft => observedDrafts.push(draft)} />
      </DraftProvider>
    ));

    await waitFor(() => {
      expect(mocks.getLiveStore).toHaveBeenCalledTimes(1);
      expect(screen.getByTestId('fallback-draft-id')).toHaveTextContent('local-draft-new');
      expect(observedDrafts).toHaveLength(1);
    });
    const fallbackBeforeStore = observedDrafts[0];

    resolveStore(store);

    await waitFor(() => {
      expect(store.listDrafts).toHaveBeenCalled();
      expect(observedDrafts.length).toBeGreaterThan(1);
    });
    expect(observedDrafts.at(-1)).toBe(fallbackBeforeStore);
  });
});
