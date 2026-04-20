/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  JSX,
  createContext,
  useContext,
  Component,
  createEffect,
  createMemo,
  createResource,
  createSignal,
  onCleanup,
  onMount,
} from 'solid-js';
import { isServer } from 'solid-js/web';

import type { DraftTask, DraftCreate, DraftUpdate, CreateTaskRequest } from '../lib/api';
import { apiClient } from '../lib/api';
import { useFocus } from './FocusContext';
import { useDraftPromptAutoSave } from '../components/task-feed/draft/useDraftPromptAutoSave';
import type { AgentSelection } from '../components/task-feed/draft/ModelMultiSelect';
import { SpecSuggestionsVM } from '~/viewmodel/spec-suggestions-vm';
import type { SpecSuggestionsProps } from '~/viewmodel/draft-card-vm';
import {
  agentToAgentSelection,
  buildBranchUpdate,
  buildRepositoryUpdate,
  countAgents,
  selectionsToAgents,
  toRepository,
  type DraftRepository,
} from '../components/task-feed/draft/draftCardUtils';
import type { SaveStatusType } from '../components/task-feed/draft/SaveStatus';
import { getLiveClock } from '~/services/clock';
import { getLiveStore } from '~/state/live-store';
import { Effect } from 'effect';

const createFallbackDraft = (): DraftTask => ({
  id: 'local-draft-new',
  prompt: '',
  repo: { mode: 'git', url: '', branch: 'main' },
  agents: [],
  runtime: { type: 'devcontainer' },
  delivery: { mode: 'pr' },
  createdAt: new Date().toISOString(),
  updatedAt: new Date().toISOString(),
});

// DraftContext provides CRUD operations for drafts
// Draft data itself comes from route-level fetching via props (progressive enhancement)
interface DraftContextValue {
  error: () => string | null;
  drafts: () => DraftTask[];
  setInitialDrafts: (drafts: DraftTask[] | undefined) => void;
  requestDraftsRefresh: () => void;
  handleDraftTaskCreated: (draft: DraftTask, taskId: string) => Promise<void>;
  registerDraftCallbacks: (callbacks: {
    onTaskCreated?: (taskId: string) => void;
    onDraftRemoved?: (draftId: string) => void;
  }) => void;
  createDraft: (draft: DraftCreate) => Promise<DraftTask | null>;
  createTaskFromDraft: (
    draftId: string,
    taskData: CreateTaskRequest,
  ) => Promise<{ session_ids: string[] } | null>;
  removeDraft: (id: string) => Promise<boolean>;
  updateDraft: (id: string, updates: Partial<DraftUpdate>) => Promise<boolean>;
  onDraftChanged?: () => void; // Callback for components to refetch after changes
}

export const DraftContext = createContext<DraftContextValue>();

interface DraftProviderProps {
  children: JSX.Element;
  onDraftChanged?: () => void; // Optional callback when drafts change
}

export const DraftProvider: Component<DraftProviderProps> = props => {
  const [error, setError] = createSignal<string | null>(null);
  // Initialize LiveStore (client-only - skip during SSR)
  const [store] = createResource(async () => {
    if (isServer) {
      return undefined;
    }
    return await getLiveStore();
  });
  const [refreshTrigger, setRefreshTrigger] = createSignal(0);
  let draftCallbacks: {
    onTaskCreated?: (taskId: string) => void;
    onDraftRemoved?: (draftId: string) => void;
  } = {};
  const notifyDraftChanged = () => props.onDraftChanged?.();

  const drafts = createMemo<DraftTask[]>(() => {
    if (!store()) return [createFallbackDraft()];
    const items = store()!.listDrafts();
    if (items.length === 0) {
      return [createFallbackDraft()];
    }
    return items;
  });

  const setInitialDrafts = (initialDrafts: DraftTask[] | undefined) => {
    if (!store()) return;
    store()!.initialize({ drafts: initialDrafts ?? [] });
  };

  const requestDraftsRefresh = () => {
    setRefreshTrigger(prev => prev + 1);
  };

  const refetchDrafts = async () => {
    if (typeof window === 'undefined' || !store()) {
      return;
    }

    try {
      await Effect.runPromise(store()!.refreshDrafts());
    } catch (err) {
      const errorMessage = err instanceof Error ? err.message : 'Failed to load draft tasks';
      setError(errorMessage);
      console.error('Failed to fetch drafts:', err);
    }
  };

  createEffect(() => {
    refreshTrigger();
    if (typeof window !== 'undefined') {
      void refetchDrafts();
    }
  });

  onMount(() => {
    if (typeof window === 'undefined') {
      return;
    }

    const handleDraftCreated = () => {
      requestDraftsRefresh();
    };

    window.addEventListener('draft-created', handleDraftCreated);

    onCleanup(() => {
      window.removeEventListener('draft-created', handleDraftCreated);
    });
  });

  const createDraft = async (draft: DraftCreate): Promise<DraftTask | null> => {
    if (!store()) return null;

    try {
      setError(null);
      if (!import.meta.env.PROD) {
        console.log('[DraftContext] Creating draft...', draft);
      }
      const fullDraft = await Effect.runPromise(store()!.createDraft(draft));
      if (!import.meta.env.PROD) {
        console.log('[DraftContext] Draft created:', fullDraft);
      }

      notifyDraftChanged();

      // Dispatch custom event for components to listen to
      if (typeof window !== 'undefined') {
        if (!import.meta.env.PROD) {
          console.log('[DraftContext] Dispatching draft-created event');
        }
        window.dispatchEvent(new CustomEvent('draft-created', { detail: fullDraft }));
      }

      return fullDraft;
    } catch (err) {
      const errorMessage = err instanceof Error ? err.message : 'Failed to create draft';
      setError(errorMessage);
      console.error('Failed to create draft:', err);
      return null;
    }
  };

  const removeDraft = async (id: string): Promise<boolean> => {
    if (!store()) return false;

    try {
      setError(null);
      await Effect.runPromise(store()!.removeDraft(id));
      notifyDraftChanged();
      draftCallbacks.onDraftRemoved?.(id);
      return true;
    } catch (err) {
      const errorMessage = err instanceof Error ? err.message : 'Failed to delete draft';
      setError(errorMessage);
      console.error('Failed to delete draft:', err);
      return false;
    }
  };

  const updateDraft = async (id: string, updates: Partial<DraftUpdate>): Promise<boolean> => {
    if (!store()) return false;

    try {
      setError(null);
      // Use LiveStore's updateDraftLocal which handles optimistic updates and debounced saves
      store()!.updateDraftLocal(id, updates);
      notifyDraftChanged();
      return true;
    } catch (err) {
      const errorMessage = err instanceof Error ? err.message : 'Failed to update draft';
      setError(errorMessage);
      console.error(`Failed to update draft:`, err);
      return false;
    }
  };

  const createTaskFromDraft = async (
    draftId: string,
    taskData: CreateTaskRequest,
  ): Promise<{ session_ids: string[] } | null> => {
    if (!store()) return null;

    try {
      setError(null);
      const response = await Effect.runPromise(store()!.createTask(draftId, taskData));
      notifyDraftChanged();
      return response;
    } catch (err) {
      const errorMessage = err instanceof Error ? err.message : 'Failed to create task';
      setError(errorMessage);
      console.error('Failed to create task:', err);
      return null;
    }
  };

  const handleDraftTaskCreated = async (draft: DraftTask, taskId: string) => {
    // LiveStore.createTask already removes the draft, but we keep this for backwards compatibility
    // in case the draft wasn't removed (e.g., error handling)
    const storeInstance = store();
    if (storeInstance && storeInstance.getDraft(draft.id)) {
      await removeDraft(draft.id);
    }
    draftCallbacks.onTaskCreated?.(taskId);
  };

  const registerDraftCallbacks: DraftContextValue['registerDraftCallbacks'] = callbacks => {
    draftCallbacks = callbacks;
  };

  const value: DraftContextValue = {
    error,
    drafts,
    setInitialDrafts,
    requestDraftsRefresh,
    handleDraftTaskCreated,
    registerDraftCallbacks,
    createDraft,
    createTaskFromDraft,
    removeDraft,
    updateDraft,
  };

  return <DraftContext.Provider value={value}>{props.children}</DraftContext.Provider>;
};

export const useDrafts = () => {
  const context = useContext(DraftContext);
  if (!context) {
    throw new Error('useDrafts must be used within a DraftProvider');
  }
  return context;
};

export type DraftCardState = {
  draft: () => DraftTask;
  isSelected: () => boolean;
  prompt: () => string;
  saveStatus: () => SaveStatusType;
  registerPromptTextarea: (element: HTMLTextAreaElement) => void;
  schedulePromptSave: (value: string) => void;
  onPromptKeyDown: (event: KeyboardEvent) => void;
  onPromptFocus: () => void;
  selectedRepository: () => DraftRepository | null;
  changeRepository: (repository: DraftRepository | null) => void;
  selectedBranch: () => string;
  changeBranch: (branch: string | null) => void;
  AgentSelections: () => AgentSelection[];
  changeAgentSelections: (selections: AgentSelection[]) => void;
  canSubmit: () => boolean;
  isSubmitting: () => boolean;
  submit: () => Promise<void>;
  removeDraft: () => Promise<void>;
  specSuggestionsProps: () => SpecSuggestionsProps;
};

const DraftCardStateContext = createContext<DraftCardState>();

const createDraftCardState = (getDraft: () => DraftTask): DraftCardState => {
  const { setDraftFocus, updateDraftAgentCount, keyboardSelectedIndex } = useFocus();
  const {
    drafts,
    updateDraft,
    removeDraft,
    createTaskFromDraft,
    handleDraftTaskCreated,
    requestDraftsRefresh,
  } = useDrafts();

  const [isSubmitting, setIsSubmitting] = createSignal(false);
  const [AgentSelections, setAgentSelections] = createSignal<AgentSelection[]>([]);
  let textareaRef: HTMLTextAreaElement | undefined;

  const draft = createMemo(() => getDraft());

  const draftIndex = createMemo(() => drafts().findIndex(item => item.id === draft().id));
  const isSelected = createMemo(() => keyboardSelectedIndex() === draftIndex());

  const registerPromptTextarea = (element: HTMLTextAreaElement) => {
    textareaRef = element;
  };

  const autoSave = useDraftPromptAutoSave({
    initialPrompt: () => draft().prompt || '',
    onSave: async value => {
      await updateDraft(draft().id, { prompt: value });
    },
    clock: getLiveClock(),
  });

  createEffect(() => {
    if (isSelected() && textareaRef && typeof window !== 'undefined') {
      if (document.activeElement !== textareaRef) {
        textareaRef.focus();
        setDraftFocus(draft().id, countAgents(AgentSelections()));
      }
    }
  });

  const handlePromptFocus = () => {
    setDraftFocus(draft().id, countAgents(AgentSelections()));
  };

  const changeAgentSelections = (selections: AgentSelection[]) => {
    setAgentSelections(selections);
    updateDraftAgentCount(draft().id, countAgents(selections));
    void updateDraft(draft().id, { agents: selectionsToAgents(selections) });
  };

  const remove = async () => {
    const success = await removeDraft(draft().id);
    if (!success) {
      requestDraftsRefresh();
    }
  };

  const selectedRepository = createMemo(() => toRepository(draft()));

  const changeRepository = (repository: DraftRepository | null) => {
    if (!repository) {
      return;
    }
    void updateDraft(draft().id, {
      repo: buildRepositoryUpdate(draft(), repository),
    });
  };

  const selectedBranch = createMemo(() => draft().repo?.branch || '');

  const changeBranch = (branch: string | null) => {
    void updateDraft(draft().id, {
      repo: buildBranchUpdate(draft(), branch),
    });
  };

  const canSubmit = createMemo(() =>
    Boolean(
      autoSave.prompt().trim() &&
        selectedRepository() &&
        selectedBranch() &&
        countAgents(AgentSelections()) > 0,
    ),
  );

  const submit = async () => {
    if (!canSubmit() || isSubmitting()) return;

    setIsSubmitting(true);
    try {
      const selections = AgentSelections();
      const agents = selections.length > 0 ? selectionsToAgents(selections) : draft().agents;
      const primaryAgent = agents?.[0];
      if (!primaryAgent) {
        throw new Error('No agent selected');
      }

      const repository = selectedRepository();
      if (!repository?.url) {
        throw new Error('No repository selected');
      }

      const taskData: CreateTaskRequest = {
        prompt: autoSave.prompt(),
        repo: {
          mode: 'git' as const,
          url: repository.url,
          branch: selectedBranch(),
        },
        runtime: {
          type: 'devcontainer' as const,
        },
        agents: [
          {
            type: primaryAgent.type,
            version: primaryAgent.version,
          },
        ],
        output: {
          format: 'text',
          flavor: 'native',
        },
      };

      // Include selected spec file paths as context files
      const contextFiles = specSuggestionsVm.selectedFilePaths;
      if (contextFiles.length > 0) {
        taskData.contextFiles = contextFiles;
      }

      const response = await createTaskFromDraft(draft().id, taskData);
      if (response) {
        await Promise.all(response.session_ids.map(id => handleDraftTaskCreated(draft(), id)));
      }
    } catch (error) {
      console.error('Failed to create task:', error);
    } finally {
      setIsSubmitting(false);
    }
  };

  const handlePromptKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'Enter' && !event.shiftKey) {
      if (canSubmit()) {
        event.preventDefault();
        void submit();
      }
    }
  };

  // ===========================================================================
  // Spec suggestions — debounced semantic search
  // ===========================================================================

  const specSuggestionsVm = new SpecSuggestionsVM({ threshold: 0.3 });
  const [specVmVersion, setSpecVmVersion] = createSignal(0);
  const bumpSpecVm = () => setSpecVmVersion(v => v + 1);
  const [specCollapsed, setSpecCollapsed] = createSignal(true);
  let specSearchTimer: ReturnType<typeof setTimeout> | undefined;

  // Debounced spec search effect
  createEffect(() => {
    const promptText = autoSave.prompt();
    const repo = selectedRepository();

    // Clear previous timer
    if (specSearchTimer !== undefined) {
      clearTimeout(specSearchTimer);
      specSearchTimer = undefined;
    }

    // Don't search if prompt too short or no repo
    if (!promptText || promptText.trim().length < 10 || !repo?.url) {
      if (specSuggestionsVm.status !== 'idle') {
        specSuggestionsVm.setIdle();
        bumpSpecVm();
      }
      return;
    }

    // Debounce 500ms
    specSearchTimer = setTimeout(async () => {
      specSuggestionsVm.setSearching();
      bumpSpecVm();

      try {
        // TODO: workspace path derivation may need adjustment — using repo URL for now
        const response = await apiClient.semanticSearch({
          workspacePath: repo.url!,
          query: promptText.trim(),
          limit: 10,
        });
        specSuggestionsVm.setResults(response.results);
        // Auto-expand when results arrive
        if (response.results.length > 0) {
          setSpecCollapsed(false);
        }
      } catch (err) {
        specSuggestionsVm.setError(err instanceof Error ? err.message : 'Search failed');
      }
      bumpSpecVm();
    }, 500);
  });

  // Clear results when repository changes
  createEffect(() => {
    selectedRepository(); // track dependency
    specSuggestionsVm.clear();
    bumpSpecVm();
  });

  // Cleanup timer
  onCleanup(() => {
    if (specSearchTimer !== undefined) {
      clearTimeout(specSearchTimer);
    }
  });

  // Build spec suggestions props (reactive via specVmVersion)
  const specSuggestionsProps = createMemo((): SpecSuggestionsProps => {
    specVmVersion(); // reactive dependency
    return {
      items: specSuggestionsVm.items,
      status: specSuggestionsVm.status,
      error: specSuggestionsVm.error,
      hasManualOverrides: specSuggestionsVm.hasManualOverrides,
      isPanelVisible: specSuggestionsVm.isPanelVisible,
      isCollapsed: specCollapsed(),
      selectedCount: specSuggestionsVm.selectedFilePaths.length,
      totalCount: specSuggestionsVm.resultCount,
      onToggleCollapse: () => setSpecCollapsed(prev => !prev),
      onCycleFileState: (path: string) => {
        specSuggestionsVm.cycleFileState(path);
        bumpSpecVm();
      },
      onClearOverrides: () => {
        specSuggestionsVm.clearOverrides();
        bumpSpecVm();
      },
    };
  });

  // ===========================================================================

  const syncAgentSelectionsFromDraft = () => {
    const agents = draft().agents || [];
    if (agents.length === 0) {
      return;
    }

    const selections = agents.map(agentToAgentSelection);
    const currentKey = JSON.stringify(AgentSelections());
    const nextKey = JSON.stringify(selections);
    if (currentKey !== nextKey) {
      setAgentSelections(selections);
    }
    updateDraftAgentCount(draft().id, countAgents(selections));
  };

  onMount(() => {
    syncAgentSelectionsFromDraft();
  });

  createEffect(() => {
    syncAgentSelectionsFromDraft();
  });

  return {
    draft,
    isSelected,
    prompt: autoSave.prompt,
    saveStatus: autoSave.saveStatus,
    registerPromptTextarea,
    schedulePromptSave: autoSave.scheduleAutoSave,
    onPromptKeyDown: handlePromptKeyDown,
    onPromptFocus: handlePromptFocus,
    selectedRepository,
    changeRepository,
    selectedBranch,
    changeBranch,
    AgentSelections,
    changeAgentSelections,
    canSubmit,
    isSubmitting,
    submit,
    removeDraft: remove,
    specSuggestionsProps,
  };
};

type DraftCardStateProviderProps = {
  draft: DraftTask;
  children: JSX.Element;
};

export const DraftCardStateProvider: Component<DraftCardStateProviderProps> = props => {
  const state = createDraftCardState(() => props.draft);
  return (
    <DraftCardStateContext.Provider value={state}>{props.children}</DraftCardStateContext.Provider>
  );
};

export const useDraftCardState = (): DraftCardState => {
  const context = useContext(DraftCardStateContext);
  if (!context) {
    throw new Error('useDraftCardState must be used within a DraftCardStateProvider');
  }
  return context;
};
