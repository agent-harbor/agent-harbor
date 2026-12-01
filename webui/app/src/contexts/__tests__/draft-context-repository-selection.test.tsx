/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { Effect } from 'effect';
import { For, createSignal } from 'solid-js';

import type { CreateTaskRequest, DraftTask, DraftUpdate } from '../../lib/api';
import {
  DraftCardStateProvider,
  DraftProvider,
  useDraftCardState,
  useDrafts,
} from '../DraftContext';
import { FocusProvider } from '../FocusContext';
import { DraftTaskCard } from '../../components/task-feed/draft/DraftTaskCard';
import {
  NO_REPOSITORY,
  type DraftRepository,
} from '@agent-harbor/webui-shared/components/task-feed/draft/draftCardUtils';

const mocks = vi.hoisted(() => ({
  getLiveStore: vi.fn(),
  getExtensionDefaults: vi.fn(),
  semanticSearch: vi.fn(),
}));

vi.mock('~/state/live-store', () => ({
  getLiveStore: mocks.getLiveStore,
}));

vi.mock('~/lib/api', async () => {
  const actual = await vi.importActual<typeof import('~/lib/api')>('~/lib/api');
  return {
    ...actual,
    apiClient: {
      ...actual.apiClient,
      getExtensionDefaults: mocks.getExtensionDefaults,
      semanticSearch: mocks.semanticSearch,
    },
  };
});

const initialDraft: DraftTask = {
  id: 'draft-repository-state',
  prompt: 'Run',
  repo: {
    mode: 'git',
    url: 'https://github.com/example/initial.git',
    branch: 'main',
  },
  agents: [{ type: 'codex', version: 'latest', instances: 1 }],
  runtime: { type: 'devcontainer' },
  delivery: { mode: 'pr' },
  createdAt: '2026-08-24T00:00:00Z',
  updatedAt: '2026-08-24T00:00:00Z',
};

const nextGitRepository: DraftRepository = {
  id: 'https://github.com/example/next.git',
  name: 'next',
  mode: 'git',
  url: 'https://github.com/example/next.git',
  branch: 'dev',
};

function createMockStore(initialDrafts: DraftTask[] = [initialDraft]) {
  const draftMap = new Map(initialDrafts.map(draft => [draft.id, draft]));
  const draftListeners = new Set<() => void>();

  const notifyDraftsChanged = () => {
    for (const listener of draftListeners) listener();
  };

  const store = {
    listDrafts: vi.fn(() => Array.from(draftMap.values())),
    getDraft: vi.fn((id: string) => draftMap.get(id)),
    subscribeDraftChanges: vi.fn((listener: () => void) => {
      draftListeners.add(listener);
      return () => draftListeners.delete(listener);
    }),
    initialize: vi.fn(({ drafts }: { drafts?: DraftTask[] }) => {
      if (drafts === undefined) return;
      draftMap.clear();
      for (const draft of drafts) draftMap.set(draft.id, draft);
      notifyDraftsChanged();
    }),
    refreshDrafts: vi.fn(() => Effect.succeed(undefined)),
    updateDraftLocal: vi.fn((id: string, updates: Partial<DraftUpdate>) => {
      const draft = draftMap.get(id);
      if (!draft) return;
      draftMap.set(id, {
        ...draft,
        ...updates,
        updatedAt: '2026-08-24T00:00:01Z',
      });
      notifyDraftsChanged();
    }),
    createTask: vi.fn((_draftId: string, _request: CreateTaskRequest) =>
      Effect.succeed({ session_ids: ['session-repository-free'] }),
    ),
    removeDraft: vi.fn((id: string) =>
      Effect.sync(() => {
        draftMap.delete(id);
        notifyDraftsChanged();
      }),
    ),
    createDraft: vi.fn((draft: Omit<DraftTask, 'id' | 'createdAt' | 'updatedAt'>) =>
      Effect.succeed({
        ...draft,
        id: 'draft-created-after-mount',
        createdAt: '2026-08-26T00:00:00Z',
        updatedAt: '2026-08-26T00:00:00Z',
      }),
    ),
    setDraftFocus: vi.fn(),
    setSessionFocus: vi.fn(),
    setModalFocus: vi.fn(),
    clearFocus: vi.fn(),
    getFocusState: vi.fn(() => ({ focusedElement: 'none' as const })),
  };

  return {
    store,
    draftListenerCount: () => draftListeners.size,
    replaceDraft(draft: DraftTask) {
      draftMap.set(draft.id, draft);
      notifyDraftsChanged();
    },
  };
}

type TomSelectHandle = {
  options: Record<string, unknown>;
  setValue: (value: string) => void;
};

async function selectRepository(value: string): Promise<void> {
  const wrapper = screen.getByTestId('repo-selector');
  const select = wrapper.querySelector('select') as
    | (HTMLSelectElement & { tomselect?: TomSelectHandle })
    | null;

  await waitFor(() => {
    expect(select?.tomselect).toBeDefined();
    expect(select?.tomselect?.options[value]).toBeDefined();
  });
  select!.tomselect!.setValue(value);
}

function ConnectedDrafts() {
  const { drafts } = useDrafts();
  return (
    <For each={drafts()}>
      {draft => (
        <DraftTaskCard
          draft={draft}
          availableRepositories={[NO_REPOSITORY, nextGitRepository]}
          availableBranches={['main', 'dev', 'release']}
          availableModels={['Codex latest']}
        />
      )}
    </For>
  );
}

function DraftStateProbe() {
  const state = useDraftCardState();
  return (
    <div>
      <span data-testid="selected-repository-name">{state.selectedRepository()?.name}</span>
      <span data-testid="selected-branch-name">{state.selectedBranch()}</span>
      <button onClick={() => state.changeRepository(nextGitRepository)}>
        Select next Git repo
      </button>
    </div>
  );
}

function ConnectedDraftState() {
  const { drafts } = useDrafts();
  return (
    <For each={drafts()}>
      {draft => (
        <DraftCardStateProvider draft={draft}>
          <DraftStateProbe />
        </DraftCardStateProvider>
      )}
    </For>
  );
}

function DraftInitializationProbe() {
  const { createDraft, error } = useDrafts();
  const [createdId, setCreatedId] = createSignal('');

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
      <span data-testid="created-draft-id">{createdId()}</span>
      <span data-testid="draft-context-error">{error() ?? ''}</span>
    </div>
  );
}

describe('DraftContext repository selection propagation', () => {
  let mockStore: ReturnType<typeof createMockStore>;

  beforeEach(() => {
    mockStore = createMockStore();
    mocks.getLiveStore.mockResolvedValue(mockStore.store);
    mocks.getExtensionDefaults.mockResolvedValue({ effective: [] });
    mocks.semanticSearch.mockResolvedValue({ results: [] });
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('initializes the client store after mount and enables persisted draft creation', async () => {
    let resolveStore!: (store: typeof mockStore.store) => void;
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
    });

    fireEvent.click(screen.getByRole('button', { name: 'Create persisted draft' }));
    expect(mockStore.store.createDraft).not.toHaveBeenCalled();

    resolveStore(mockStore.store);

    await waitFor(() => {
      expect(screen.getByTestId('created-draft-id')).toHaveTextContent('draft-created-after-mount');
    });
    expect(mocks.getLiveStore).toHaveBeenCalledTimes(1);
    expect(mockStore.store.createDraft).toHaveBeenCalledTimes(1);
    expect(mockStore.store.createDraft).toHaveBeenCalledWith({
      prompt: '',
      repo: { mode: 'none' },
      agents: [],
      runtime: { type: 'local' },
      delivery: { mode: 'patch' },
    });
    expect(screen.getByTestId('draft-context-error')).toHaveTextContent('');
  });

  it('reports one initialization failure without retrying or mutating a draft', async () => {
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

    fireEvent.click(screen.getByRole('button', { name: 'Create persisted draft' }));

    await waitFor(() => {
      expect(screen.getByTestId('created-draft-id')).toHaveTextContent('not-created');
    });
    expect(mocks.getLiveStore).toHaveBeenCalledTimes(1);
    expect(mockStore.store.createDraft).not.toHaveBeenCalled();
    expect(consoleError).toHaveBeenCalledTimes(1);
    expect(consoleError).toHaveBeenCalledWith(
      '[DraftContext] LiveStore initialization failed:',
      initializationError,
    );
    consoleError.mockRestore();
  });

  it('emits a repository-free request from the real connected selector', async () => {
    render(() => (
      <FocusProvider>
        <DraftProvider>
          <ConnectedDrafts />
        </DraftProvider>
      </FocusProvider>
    ));

    await waitFor(() => {
      expect(screen.getByTestId('repo-selector').getAttribute('aria-label')).toBe(
        'Repository: initial',
      );
      expect(screen.getByTestId('branch-selector').getAttribute('aria-label')).toBe('Branch: main');
    });

    // Reproduce the production action through TomSelect itself. The stateful
    // wrapper, conditional branch control, validity, and request builder must all
    // observe the same repository-free value as the widget's selected item.
    await selectRepository(NO_REPOSITORY.id);
    await waitFor(() => {
      const repositorySelector = screen.getByTestId('repo-selector');
      expect(repositorySelector.getAttribute('aria-label')).toBe('Repository: No repository');
      expect(
        repositorySelector.querySelectorAll('.ts-control .item[data-value="__no_repository__"]'),
      ).toHaveLength(1);
      expect(screen.queryByTestId('branch-selector')).toBeNull();
      expect(
        (screen.getByRole('button', { name: 'Create task' }) as HTMLButtonElement).disabled,
      ).toBe(false);
    });

    fireEvent.click(screen.getByRole('button', { name: 'Create task' }));

    await waitFor(() => {
      expect(mockStore.store.createTask).toHaveBeenCalledTimes(1);
    });
    expect(mockStore.store.createTask).toHaveBeenCalledWith(initialDraft.id, {
      prompt: initialDraft.prompt,
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      agents: [{ type: 'codex', version: 'latest' }],
      output: { format: 'text', flavor: 'native' },
    });
  });

  it('renders an empty-store fallback as a valid repository-free draft', async () => {
    mockStore = createMockStore([]);
    mocks.getLiveStore.mockResolvedValue(mockStore.store);

    render(() => (
      <FocusProvider>
        <DraftProvider>
          <ConnectedDrafts />
        </DraftProvider>
      </FocusProvider>
    ));

    await waitFor(() => {
      const repositorySelector = screen.getByTestId('repo-selector');
      expect(repositorySelector.getAttribute('aria-label')).toBe('Repository: No repository');
      expect(
        repositorySelector.querySelectorAll('.ts-control .item[data-value="__no_repository__"]'),
      ).toHaveLength(1);
      expect(screen.queryByTestId('branch-selector')).toBeNull();
    });
  });

  it('keeps normal Git selections synchronized with upstream replacements', async () => {
    const { unmount } = render(() => (
      <FocusProvider>
        <DraftProvider>
          <ConnectedDraftState />
        </DraftProvider>
      </FocusProvider>
    ));

    await waitFor(() => {
      expect(screen.getByTestId('selected-repository-name').textContent).toBe('initial');
      expect(screen.getByTestId('selected-branch-name').textContent).toBe('main');
    });

    fireEvent.click(screen.getByRole('button', { name: 'Select next Git repo' }));
    await waitFor(() => {
      expect(screen.getByTestId('selected-repository-name').textContent).toBe('next');
      expect(screen.getByTestId('selected-branch-name').textContent).toBe('dev');
    });
    expect(mockStore.store.updateDraftLocal).toHaveBeenLastCalledWith(initialDraft.id, {
      repo: {
        mode: 'git',
        url: nextGitRepository.url,
        branch: nextGitRepository.branch,
      },
    });

    // Server refreshes replace DraftTask objects. The connected state must not
    // retain the prior optimistic selection when a newer upstream draft arrives.
    mockStore.replaceDraft({
      ...initialDraft,
      repo: {
        mode: 'git',
        url: 'https://github.com/example/external.git',
        branch: 'release',
      },
      updatedAt: '2026-08-24T00:00:02Z',
    });
    await waitFor(() => {
      expect(screen.getByTestId('selected-repository-name').textContent).toBe('external');
      expect(screen.getByTestId('selected-branch-name').textContent).toBe('release');
    });

    expect(mockStore.draftListenerCount()).toBe(1);
    unmount();
    expect(mockStore.draftListenerCount()).toBe(0);
  });
});
