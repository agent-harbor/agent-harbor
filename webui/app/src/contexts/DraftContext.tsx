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
  createSignal,
  onMount,
} from 'solid-js';

import { useFocus } from './FocusContext';
import { useDraftPromptAutoSave } from '../components/task-feed/draft/useDraftPromptAutoSave';
import type { AgentSelection } from '../components/common/ModelsDropdown';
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
import { useStore } from '../livestore/LiveStoreProvider';
import { events, activeDraftsQuery, type DraftRow } from '../livestore/schema';

// Draft types matching LiveStore schema
export interface DraftAgent {
  type: string;
  version: string;
  instances: number;
}

export interface DraftTask {
  id: string;
  prompt: string;
  repo: {
    mode: 'git' | 'upload' | 'none';
    url?: string;
    branch?: string;
  };
  agents: DraftAgent[];
  runtime: {
    type: 'devcontainer' | 'local' | 'disabled';
  };
  delivery: {
    mode: 'pr' | 'branch' | 'patch';
  };
  createdAt: string;
  updatedAt: string;
}

export interface DraftUpdate {
  prompt?: string;
  repo?: Partial<DraftTask['repo']>;
  agents?: DraftAgent[];
  runtime?: Partial<DraftTask['runtime']>;
  delivery?: Partial<DraftTask['delivery']>;
}

/** Convert a LiveStore DraftRow to a DraftTask */
const rowToDraftTask = (row: DraftRow): DraftTask => {
  let agents: DraftAgent[] = [];
  try {
    agents = JSON.parse(row.agentsJson || '[]');
  } catch {
    agents = [];
  }

  return {
    id: row.id,
    prompt: row.prompt,
    repo: {
      mode: (row.repoMode as DraftTask['repo']['mode']) || 'git',
      url: row.repoUrl || undefined,
      branch: row.repoBranch || undefined,
    },
    agents,
    runtime: {
      type: (row.runtimeType as DraftTask['runtime']['type']) || 'devcontainer',
    },
    delivery: {
      mode: (row.deliveryMode as DraftTask['delivery']['mode']) || 'pr',
    },
    createdAt: row.createdAt.toISOString(),
    updatedAt: row.updatedAt.toISOString(),
  };
};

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
interface DraftContextValue {
  error: () => string | null;
  drafts: () => DraftTask[];
  requestDraftsRefresh: () => void;
  handleDraftTaskCreated: (draft: DraftTask, taskId: string) => Promise<void>;
  registerDraftCallbacks: (callbacks: {
    onTaskCreated?: (taskId: string) => void;
    onDraftRemoved?: (draftId: string) => void;
  }) => void;
  createDraft: (
    draft: Omit<DraftTask, 'id' | 'createdAt' | 'updatedAt'>,
  ) => Promise<DraftTask | null>;
  removeDraft: (id: string) => Promise<boolean>;
  updateDraft: (id: string, updates: Partial<DraftUpdate>) => Promise<boolean>;
}

const DraftContext = createContext<DraftContextValue>();

interface DraftProviderProps {
  children: JSX.Element;
}

export const DraftProvider: Component<DraftProviderProps> = props => {
  const store = useStore();
  const [error, setError] = createSignal<string | null>(null);
  const [draftsFromStore, setDraftsFromStore] = createSignal<DraftTask[]>([]);
  let draftCallbacks: {
    onTaskCreated?: (taskId: string) => void;
    onDraftRemoved?: (draftId: string) => void;
  } = {};

  // Use a reactive subscription to query drafts from LiveStore
  onMount(() => {
    // Initial query
    try {
      const initialRows = store.query(activeDraftsQuery);
      setDraftsFromStore(initialRows.map(rowToDraftTask));
    } catch (err) {
      console.error('[DraftContext] Failed initial drafts query:', err);
    }

    // Set up subscription for reactive updates
    // Note: We use a polling interval as a workaround since direct subscriptions
    // have compatibility issues with SolidJS's reactivity system
    // Using a longer interval to avoid excessive UI updates
    const pollInterval = setInterval(() => {
      try {
        const rows = store.query(activeDraftsQuery);
        // Only update if the data has actually changed
        const newDrafts = rows.map(rowToDraftTask);
        const currentDrafts = draftsFromStore();
        if (JSON.stringify(newDrafts) !== JSON.stringify(currentDrafts)) {
          setDraftsFromStore(newDrafts);
        }
      } catch (err) {
        console.error('[DraftContext] Failed to poll drafts:', err);
      }
    }, 2000); // Poll every 2 seconds

    return () => clearInterval(pollInterval);
  });

  // Always have at least one draft (fallback for empty state)
  const drafts = createMemo<DraftTask[]>(() => {
    const items = draftsFromStore();
    if (items.length === 0) {
      return [createFallbackDraft()];
    }
    return items;
  });

  const requestDraftsRefresh = () => {
    // With subscriptions, the UI updates automatically
    // This is kept for API compatibility
  };

  const createDraft = async (
    draft: Omit<DraftTask, 'id' | 'createdAt' | 'updatedAt'>,
  ): Promise<DraftTask | null> => {
    try {
      setError(null);
      const now = new Date();
      const id = `draft-${Date.now()}-${Math.random().toString(36).substr(2, 9)}`;

      // Commit event to LiveStore
      store.commit(
        events.draftCreated({
          id,
          prompt: draft.prompt,
          repoMode: draft.repo.mode,
          repoUrl: draft.repo.url || null,
          repoBranch: draft.repo.branch || null,
          runtimeType: draft.runtime.type,
          deliveryMode: draft.delivery.mode,
          agentsJson: JSON.stringify(draft.agents),
          createdAt: now,
          updatedAt: now,
        }),
      );

      const fullDraft: DraftTask = {
        ...draft,
        id,
        createdAt: now.toISOString(),
        updatedAt: now.toISOString(),
      };

      console.log('[DraftContext] Draft created:', fullDraft.id);

      // Dispatch custom event for components to listen to
      if (typeof window !== 'undefined') {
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
    try {
      setError(null);

      // For fallback draft, just skip
      if (id === 'local-draft-new') {
        return true;
      }

      // Commit delete event to LiveStore (soft delete)
      store.commit(
        events.draftDeleted({
          id,
          deletedAt: new Date(),
        }),
      );

      console.log('[DraftContext] Draft deleted:', id);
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
    try {
      setError(null);

      // For fallback draft, create it first then update
      if (id === 'local-draft-new') {
        const newDraft = await createDraft({
          prompt: updates.prompt || '',
          repo: {
            mode: updates.repo?.mode || 'git',
            url: updates.repo?.url,
            branch: updates.repo?.branch,
          },
          agents: updates.agents || [],
          runtime: { type: updates.runtime?.type || 'devcontainer' },
          delivery: { mode: updates.delivery?.mode || 'pr' },
        });
        return newDraft !== null;
      }

      const now = new Date();

      // Build update payload
      const updatePayload: Record<string, unknown> = {
        id,
        updatedAt: now,
      };

      if (updates.prompt !== undefined) {
        updatePayload.prompt = updates.prompt;
      }
      if (updates.repo?.mode !== undefined) {
        updatePayload.repoMode = updates.repo.mode;
      }
      if (updates.repo?.url !== undefined) {
        updatePayload.repoUrl = updates.repo.url || null;
      }
      if (updates.repo?.branch !== undefined) {
        updatePayload.repoBranch = updates.repo.branch || null;
      }
      if (updates.runtime?.type !== undefined) {
        updatePayload.runtimeType = updates.runtime.type;
      }
      if (updates.delivery?.mode !== undefined) {
        updatePayload.deliveryMode = updates.delivery.mode;
      }
      if (updates.agents !== undefined) {
        updatePayload.agentsJson = JSON.stringify(updates.agents);
      }

      // Commit update event to LiveStore
      store.commit(events.draftUpdated(updatePayload as Parameters<typeof events.draftUpdated>[0]));

      return true;
    } catch (err) {
      const errorMessage = err instanceof Error ? err.message : 'Failed to update draft';
      setError(errorMessage);
      console.error(`Failed to update draft:`, err);
      return false;
    }
  };

  const handleDraftTaskCreated = async (draft: DraftTask, taskId: string) => {
    try {
      const primaryAgent = draft.agents?.[0];

      // Create a session from the draft
      store.commit(
        events.sessionCreated({
          id: taskId,
          prompt: draft.prompt,
          repoUrl: draft.repo.url || null,
          repoBranch: draft.repo.branch || null,
          agentType: primaryAgent?.type || 'unknown',
          agentVersion: primaryAgent?.version || '1.0',
          status: 'queued',
          createdAt: new Date(),
        }),
      );

      console.log('[DraftContext] Session created:', taskId);

      // Remove the draft after successful session creation
      const success = await removeDraft(draft.id);
      if (!success) {
        console.error('[DraftContext] Failed to remove draft after session creation:', draft.id);
        requestDraftsRefresh();
      } else {
        console.log('[DraftContext] Draft removed after session creation:', draft.id);
      }

      draftCallbacks.onTaskCreated?.(taskId);
    } catch (err) {
      console.error('[DraftContext] Failed to create session or remove draft:', err);
      // Don't remove draft if session creation fails
      throw err;
    }
  };

  const registerDraftCallbacks: DraftContextValue['registerDraftCallbacks'] = callbacks => {
    draftCallbacks = callbacks;
  };

  const value: DraftContextValue = {
    error,
    drafts,
    requestDraftsRefresh,
    handleDraftTaskCreated,
    registerDraftCallbacks,
    createDraft,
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
};

const DraftCardStateContext = createContext<DraftCardState>();

const createDraftCardState = (getDraft: () => DraftTask): DraftCardState => {
  const { setDraftFocus, updateDraftAgentCount, keyboardSelectedIndex } = useFocus();
  const { drafts, updateDraft, removeDraft, handleDraftTaskCreated, requestDraftsRefresh } =
    useDrafts();

  const [isSubmitting, setIsSubmitting] = createSignal(false);
  const [AgentSelections, setAgentSelections] = createSignal<AgentSelection[]>([]);
  let textareaRef: HTMLTextAreaElement | undefined;
  // Track the last user-set selection to prevent sync from overwriting it
  let lastUserSelectionKey = '';
  // Track if we're currently in a user-initiated change to prevent sync interference
  let isUserChangingSelections = false;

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

  const changeAgentSelections = async (selections: AgentSelection[]) => {
    // Mark that we're in a user-initiated change to prevent sync interference
    isUserChangingSelections = true;

    setAgentSelections(selections);
    updateDraftAgentCount(draft().id, countAgents(selections));
    // Track this as a user-initiated change
    const selectionsKey = JSON.stringify(
      [...selections].sort((a, b) => a.model.localeCompare(b.model)),
    );
    lastUserSelectionKey = selectionsKey;

    try {
      await updateDraft(draft().id, { agents: selectionsToAgents(selections) });
    } finally {
      // Clear the flag after the update completes (success or failure)
      // Use a small delay to allow the ModelsDropdown to process the change
      setTimeout(() => {
        isUserChangingSelections = false;
      }, 100);
    }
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

      // Create task/session via LiveStore
      const taskId = `session-${Date.now()}`;
      const currentDraft = draft();

      // Create the session directly from current state and remove draft
      // No need to update draft first since we're creating the session immediately
      await handleDraftTaskCreated(
        {
          ...currentDraft,
          prompt: autoSave.prompt(),
          repo: {
            mode: 'git',
            url: repository.url,
            branch: selectedBranch(),
          },
          agents,
        },
        taskId,
      );

      console.log('[DraftContext] Task submitted:', taskId);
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

  const syncAgentSelectionsFromDraft = () => {
    // Skip synchronization if user is actively changing selections
    if (isUserChangingSelections) {
      return;
    }

    const agents = draft().agents || [];
    if (agents.length === 0) {
      return;
    }

    const selections = agents.map(agentToAgentSelection);
    const selectionsKey = JSON.stringify(
      [...selections].sort((a, b) => a.model.localeCompare(b.model)),
    );
    const currentSelections = AgentSelections();
    const currentKey = JSON.stringify(
      [...currentSelections].sort((a, b) => a.model.localeCompare(b.model)),
    );

    // Don't overwrite if this matches the last user-initiated selection
    // This prevents the sync from resetting the dropdown when the user is making changes
    if (selectionsKey === lastUserSelectionKey) {
      updateDraftAgentCount(draft().id, countAgents(selections));
      return;
    }

    if (currentKey !== selectionsKey) {
      setAgentSelections(selections);
      lastUserSelectionKey = selectionsKey; // Update the tracked key
    }
    updateDraftAgentCount(draft().id, countAgents(selections));
  };

  onMount(() => {
    syncAgentSelectionsFromDraft();
  });

  createEffect(() => {
    draft(); // Depend on draft changes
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
