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
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type {
  DraftTask,
  DraftCreate,
  DraftUpdate,
  CreateTaskRequest,
  ExtensionsRequest,
  ExtensionEnablementEntry,
  FleetServer,
  SessionOrigin,
} from '../lib/api';
import { apiClient } from '../lib/api';
import { createRestComposerAutocomplete } from '../lib/composer-autocomplete';
import { AutocompleteVM } from '@agent-harbor/webui-shared/viewmodel/autocomplete-vm';
import { useFocus } from './FocusContext';
import { useDraftPromptAutoSave } from '@agent-harbor/webui-shared/components/task-feed/draft/useDraftPromptAutoSave';
import type {
  LaunchAccountChoice,
  LaunchAccountSource,
  LaunchExtensionOption,
  LaunchFleetSource,
  LaunchOptions,
  LaunchSchedulingSource,
} from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';
import { SpecSuggestionsVM } from '@agent-harbor/webui-shared/viewmodel/spec-suggestions-vm';
import type {
  DraftCardInteraction,
  SpecSuggestionsProps,
} from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';
import {
  agentToAgentSelection,
  buildBranchUpdate,
  buildDraftTaskRequest,
  buildRepositoryUpdate,
  countAgents,
  selectionsToAgents,
  toRepository,
  type AgentSelection,
  type DraftFleetTarget,
  type DraftRepository,
} from '@agent-harbor/webui-shared/components/task-feed/draft/draftCardUtils';
import type { SaveStatusType } from '@agent-harbor/webui-shared/components/task-feed/draft/SaveStatus';
import { getLiveClock } from '@agent-harbor/webui-shared/services/clock';
import { getLiveStore } from '~/state/live-store';
import { Effect } from 'effect';
import { useNavigate } from '@solidjs/router';
import {
  SchedulingVM,
  resolveBrowserTimezone,
} from '@agent-harbor/webui-shared/viewmodel/scheduling-vm';
import { ScheduledTasksClient } from '@agent-harbor/webui-shared/services/scheduled-tasks-client';
import { API_BASE_URL } from '~/lib/scheduled-tasks-base-url';
import {
  buildScheduledTaskBody,
  scheduledTaskIdOf,
} from '@agent-harbor/webui-shared/viewmodel/scheduled-launch';

const createFallbackDraft = (): DraftTask => ({
  id: 'local-draft-new',
  prompt: '',
  repo: { mode: 'none' },
  agents: [],
  runtime: { type: 'local' },
  delivery: { mode: 'patch' },
  createdAt: new Date().toISOString(),
  updatedAt: new Date().toISOString(),
});

/**
 * Projects the effective enablement union (`GET /api/v1/extensions/defaults`) into the
 * session-affecting Extensions the launch dialog offers as per-task toggles
 * (EX13/EX17). Only `affects_sessions = true` entries are eligible per-task — a
 * `[[ui_plugins]]`-only workspace surface is filtered out. Each offered Extension is
 * `enabledByDefault` (it is in the effective set) and carries its stored option
 * overrides as the per-task placeholders/defaults.
 */
const mapEffectiveToLaunchExtras = (
  effective: ExtensionEnablementEntry[],
): LaunchExtensionOption[] =>
  effective
    .filter(entry => entry.affectsSessions !== false && entry.state !== 'disabled')
    .map(entry => ({
      name: entry.name,
      ...(entry.title !== undefined ? { title: entry.title } : {}),
      affectsSessions: true,
      enabledByDefault: true,
      ...(entry.options !== undefined ? { storedOptions: entry.options } : {}),
    }));

// DraftContext provides CRUD operations for drafts
// Draft data itself comes from route-level fetching via props (progressive enhancement)
interface DraftContextValue {
  error: () => string | null;
  drafts: () => DraftTask[];
  /**
   * The session-affecting Extensions offered as per-task toggles in the launch dialog
   * (EX13/EX17), sourced once from the effective enablement union. Empty until the
   * fetch resolves (or when none are session-affecting).
   */
  availableExtensions: () => LaunchExtensionOption[];
  /**
   * The local daemon's connected servers, the fleet targets a launch may name
   * (Self-Hosted-Fleet M14); empty when this machine is the only target.
   */
  fleetServers: () => FleetServer[];
  /** Why the connected servers could not be read; undefined when they were (or the route is older). */
  fleetServersError: () => string | undefined;
  /**
   * The sessions launched on the fleet from this page, with where each runs
   * (server and executor), newest first.
   */
  fleetLaunches: () => SessionOrigin[];
  /** Record sessions just launched on the fleet. */
  recordFleetLaunches: (origins: SessionOrigin[]) => void;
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
  ) => Promise<{ session_ids: string[]; origins?: SessionOrigin[] } | null>;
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
  // Route loaders already have the durable draft collection during SSR. Keep
  // that collection outside LiveStore as well: LiveStore is intentionally
  // client-only, so making it the only source would replace real server data
  // with the synthetic fallback until hydration (and in no-JS clients,
  // forever).
  const [initialDraftsForRender, setInitialDraftsForRender] = createSignal<
    DraftTask[] | undefined
  >();
  // Initialize LiveStore after hydration. A createResource fetcher that returns
  // undefined during SSR is serialized with that value, so the client can reuse
  // it without ever running the client-only initializer.
  type DraftLiveStore = Awaited<ReturnType<typeof getLiveStore>>;
  const [store, setStore] = createSignal<DraftLiveStore>();
  let storeInitialization: Promise<DraftLiveStore | undefined> | undefined;

  const initializeStore = (): Promise<DraftLiveStore | undefined> => {
    const current = store();
    if (current) {
      return Promise.resolve(current);
    }

    if (!storeInitialization) {
      storeInitialization = getLiveStore()
        .then(initialized => {
          setStore(initialized);
          return initialized;
        })
        .catch(err => {
          const errorMessage =
            err instanceof Error ? err.message : format(t`Failed to initialize draft store`);
          setError(errorMessage);
          console.error('[DraftContext] LiveStore initialization failed:', err);
          return undefined;
        });
    }

    return storeInitialization;
  };

  onMount(() => {
    void initializeStore();
  });
  const [draftVersion, setDraftVersion] = createSignal(0);
  createEffect(() => {
    const storeInstance = store();
    if (!storeInstance) return;

    const unsubscribe = storeInstance.subscribeDraftChanges(() => {
      setDraftVersion(version => version + 1);
    });
    onCleanup(unsubscribe);
  });
  const [refreshTrigger, setRefreshTrigger] = createSignal(0);
  // Offered per-task Extensions (EX13/EX17): fetch the effective enablement union once
  // (client-only) and project its session-affecting members into launch toggles.
  const [offeredExtensions] = createResource(async () => {
    if (isServer) {
      return [] as LaunchExtensionOption[];
    }
    try {
      const defaults = await apiClient.getExtensionDefaults('org');
      return mapEffectiveToLaunchExtras(defaults.effective ?? []);
    } catch {
      // The launch dialog degrades gracefully when the enablement set is
      // unreadable — it simply offers no per-task Extensions toggles.
      return [] as LaunchExtensionOption[];
    }
  });
  const availableExtensions = (): LaunchExtensionOption[] => offeredExtensions() ?? [];
  // Self-Hosted-Fleet M14: the connected servers (client-only). A server
  // connected to no other answers an empty list; an older one a 404, which
  // reads the same: this machine is the only target.
  // Any other failure is said in the launch dialog's Fleet section (POP-29's
  // designed error state), which then offers this machine alone.
  const [fleetServersError, setFleetServersError] = createSignal<string | undefined>();
  const [connectedServers] = createResource(async () => {
    if (isServer) {
      return [] as FleetServer[];
    }
    try {
      const servers = (await apiClient.listFleetServers()).servers ?? [];
      setFleetServersError(undefined);
      return servers;
    } catch (error) {
      const status = (error as { status?: unknown } | null)?.status;
      const olderServer = status === 404 || status === 405 || status === 501;
      setFleetServersError(
        olderServer ? undefined : error instanceof Error ? error.message : String(error),
      );
      return [] as FleetServer[];
    }
  });
  const fleetServers = (): FleetServer[] => connectedServers() ?? [];
  const [fleetLaunches, setFleetLaunches] = createSignal<SessionOrigin[]>([]);
  const recordFleetLaunches = (origins: SessionOrigin[]) => {
    if (origins.length === 0) return;
    setFleetLaunches(previous => [...origins, ...previous]);
  };
  let draftCallbacks: {
    onTaskCreated?: (taskId: string) => void;
    onDraftRemoved?: (draftId: string) => void;
  } = {};
  const notifyDraftChanged = () => props.onDraftChanged?.();

  const drafts = createMemo<DraftTask[]>(() => {
    draftVersion();
    if (!store()) {
      const initialDrafts = initialDraftsForRender();
      return initialDrafts && initialDrafts.length > 0 ? initialDrafts : [createFallbackDraft()];
    }
    const items = store()!.listDrafts();
    if (items.length === 0) {
      return [createFallbackDraft()];
    }
    return items;
  });

  const setInitialDrafts = (initialDrafts: DraftTask[] | undefined) => {
    const draftsToApply = initialDrafts ?? [];
    setInitialDraftsForRender(draftsToApply);
    store()?.initialize({ drafts: draftsToApply });
  };

  // `setInitialDrafts` can run synchronously during SSR/client render before
  // the asynchronous LiveStore resource resolves. Hydrate the store as soon as
  // it becomes available so the first interactive frame retains the same
  // server-provided objects and ids.
  createEffect(() => {
    const storeInstance = store();
    const initialDrafts = initialDraftsForRender();
    if (!storeInstance || initialDrafts === undefined) return;
    storeInstance.initialize({ drafts: initialDrafts });
  });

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
      const errorMessage =
        err instanceof Error ? err.message : format(t`Failed to load draft tasks`);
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
    const storeInstance = await initializeStore();
    if (!storeInstance) return null;

    try {
      setError(null);
      if (!import.meta.env.PROD) {
        console.log('[DraftContext] Creating draft...', draft);
      }
      const fullDraft = await Effect.runPromise(storeInstance.createDraft(draft));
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
      const errorMessage = err instanceof Error ? err.message : format(t`Failed to create draft`);
      setError(errorMessage);
      console.error('Failed to create draft:', err);
      return null;
    }
  };

  const removeDraft = async (id: string): Promise<boolean> => {
    const storeInstance = await initializeStore();
    if (!storeInstance) return false;

    try {
      setError(null);
      await Effect.runPromise(storeInstance.removeDraft(id));
      notifyDraftChanged();
      draftCallbacks.onDraftRemoved?.(id);
      return true;
    } catch (err) {
      const errorMessage = err instanceof Error ? err.message : format(t`Failed to delete draft`);
      setError(errorMessage);
      console.error('Failed to delete draft:', err);
      return false;
    }
  };

  const updateDraft = async (id: string, updates: Partial<DraftUpdate>): Promise<boolean> => {
    const storeInstance = await initializeStore();
    if (!storeInstance) return false;

    try {
      setError(null);
      // Use LiveStore's updateDraftLocal which handles optimistic updates and debounced saves
      storeInstance.updateDraftLocal(id, updates);
      notifyDraftChanged();
      return true;
    } catch (err) {
      const errorMessage = err instanceof Error ? err.message : format(t`Failed to update draft`);
      setError(errorMessage);
      console.error(`Failed to update draft:`, err);
      return false;
    }
  };

  const createTaskFromDraft = async (
    draftId: string,
    taskData: CreateTaskRequest,
  ): Promise<{ session_ids: string[]; origins?: SessionOrigin[] } | null> => {
    const storeInstance = await initializeStore();
    if (!storeInstance) return null;

    try {
      setError(null);
      const response = await Effect.runPromise(storeInstance.createTask(draftId, taskData));
      notifyDraftChanged();
      return response;
    } catch (err) {
      const errorMessage = err instanceof Error ? err.message : format(t`Failed to create task`);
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
    availableExtensions,
    fleetServers,
    fleetServersError,
    fleetLaunches,
    recordFleetLaunches,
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

/** A new, empty draft: what "New conversation" (Ctrl+N) and the empty dashboard's button create. */
export const BLANK_DRAFT: DraftCreate = {
  prompt: '',
  repo: { mode: 'none' },
  agents: [],
  runtime: { type: 'local' },
  delivery: { mode: 'patch' },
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
  /** Whether the user edited this form or tried to launch it; gates validation messages. */
  interaction: () => DraftCardInteraction;
  submit: () => Promise<void>;
  removeDraft: () => Promise<void>;
  /** Session-affecting Extensions offered as per-task toggles in the launch dialog. */
  launchExtensions: () => LaunchExtensionOption[];
  /** The fleet targets the launch dialog offers (Self-Hosted-Fleet M14). */
  launchFleet: () => LaunchFleetSource | undefined;
  /**
   * The account picker's source for the launch dialog's Account rows, one per
   * agent of the draft (WPAR-AREQ4); absent while the draft has no agent.
   */
  launchAccounts: () => LaunchAccountSource | undefined;
  /**
   * The launch dialog's Scheduling section (POP-29): Schedule stores the task
   * the dialog would launch as a scheduled task (`POST /api/v1/scheduled-tasks`)
   * and opens its page. Absent during server rendering.
   */
  launchScheduling: LaunchSchedulingSource | undefined;
  /**
   * Applies the launch dialog: stashes the per-task Extensions request the dialog
   * assembled (EX13/EX17) then submits, so the created task's `CreateTaskRequest`
   * carries `extensions` through the standard create path.
   */
  applyLaunchOptions: (options: LaunchOptions) => void;
  specSuggestionsProps: () => SpecSuggestionsProps;
  /**
   * The prompt's autocomplete (WAC-AREQ1): a new task's, completing against
   * the draft's repository at its branch.
   */
  autocomplete: AutocompleteVM;
};

/** One completion service for every draft card (its repository list is read once). */
let draftAutocompleteService: ReturnType<typeof createRestComposerAutocomplete> | undefined;

const DraftCardStateContext = createContext<DraftCardState>();

const createDraftCardState = (getDraft: () => DraftTask): DraftCardState => {
  const { setDraftFocus, updateDraftAgentCount, keyboardSelectedIndex } = useFocus();
  const {
    drafts,
    availableExtensions,
    fleetServers,
    fleetServersError,
    recordFleetLaunches,
    updateDraft,
    removeDraft,
    createTaskFromDraft,
    handleDraftTaskCreated,
    requestDraftsRefresh,
  } = useDrafts();

  const [isSubmitting, setIsSubmitting] = createSignal(false);
  const [AgentSelections, setAgentSelections] = createSignal<AgentSelection[]>([]);
  // Validation messages wait for the user: an untouched form is not in error.
  // Only user-driven handlers below record interaction, never the programmatic
  // syncs (draft hydration, the default-branch fill).
  const [interaction, setInteraction] = createSignal<DraftCardInteraction>({});
  const markEdited = () => {
    if (!interaction().edited) setInteraction(prev => ({ ...prev, edited: true }));
  };
  const markSubmitAttempted = () => {
    if (!interaction().submitAttempted) {
      setInteraction(prev => ({ ...prev, submitAttempted: true }));
    }
  };
  // The per-task Extensions request assembled by the launch dialog (EX13/EX17),
  // stashed by applyLaunchOptions so submit() threads it onto CreateTaskRequest.
  const [pendingLaunchExtensions, setPendingLaunchExtensions] = createSignal<
    ExtensionsRequest | undefined
  >(undefined);
  // The fleet target chosen in the launch dialog (Self-Hosted-Fleet M14).
  const [pendingLaunchFleet, setPendingLaunchFleet] = createSignal<DraftFleetTarget | undefined>(
    undefined,
  );
  // What the launch dialog's Account rows chose (ACCP-AREQ2), stashed by
  // applyLaunchOptions so submit() threads it onto each agent's settings.
  const [pendingAccountChoices, setPendingAccountChoices] = createSignal<LaunchAccountChoice[]>([]);
  // Self-Hosted-Fleet M14 / POP-29: the Fleet section is always offered; with
  // no connected server it says the task runs on this machine.
  const launchFleet = createMemo((): LaunchFleetSource | undefined => {
    const error = fleetServersError();
    return {
      servers: fleetServers(),
      loadExecutors: async server => (await apiClient.listFleetServerExecutors(server)).items ?? [],
      ...(error ? { error } : {}),
    };
  });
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
    markEdited();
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

  // WPAR-AREQ4: one Account row per agent of the draft. The picker reads the
  // items the server answers for the agent; the draft's repository (when it has
  // one) tells the server whose LLM policy applies to the launch.
  const launchAccounts = createMemo((): LaunchAccountSource | undefined => {
    const agents = selectionsToAgents(AgentSelections()).map(agent => agent.type);
    if (agents.length === 0) return undefined;
    return {
      agents,
      load: agent => {
        const repository = selectedRepository();
        const repo = repository?.mode === 'none' ? undefined : repository?.url;
        return apiClient.getAccountPicker({ agent, ...(repo ? { repo } : {}) });
      },
    };
  });

  const changeRepository = (repository: DraftRepository | null) => {
    if (!repository) {
      return;
    }
    markEdited();
    void updateDraft(draft().id, {
      repo: buildRepositoryUpdate(draft(), repository),
    });
  };

  const selectedBranch = createMemo(() => draft().repo?.branch || '');

  draftAutocompleteService ??= createRestComposerAutocomplete(apiClient);
  const autocomplete = new AutocompleteVM({
    service: draftAutocompleteService,
    context: () => {
      const repository = selectedRepository();
      const url = repository?.mode === 'none' ? undefined : repository?.url;
      const branch = selectedBranch();
      return {
        mode: 'new-task' as const,
        ...(url ? { repositoryUrl: url } : {}),
        ...(url && branch ? { branch } : {}),
      };
    },
  });
  onCleanup(() => autocomplete.dispose());

  const changeBranch = (branch: string | null) => {
    void updateDraft(draft().id, {
      repo: buildBranchUpdate(draft(), branch),
    });
  };

  const canSubmit = createMemo(() =>
    Boolean(
      autoSave.prompt().trim() &&
        selectedRepository() &&
        (selectedRepository()?.mode === 'none' || selectedBranch()) &&
        countAgents(AgentSelections()) > 0,
    ),
  );

  const submit = async () => {
    if (isSubmitting()) return;
    if (!canSubmit()) {
      markSubmitAttempted();
      return;
    }

    setIsSubmitting(true);
    try {
      const fleet = pendingLaunchFleet();
      const taskData = buildTaskData();

      const response = await createTaskFromDraft(draft().id, taskData);
      if (response) {
        if (fleet !== undefined) {
          // Where each session runs, as the daemon reports it; the chosen
          // target when an older daemon reports nothing.
          const origins =
            response.origins && response.origins.length > 0
              ? response.origins
              : response.session_ids.map(sessionId => ({
                  sessionId,
                  server: fleet.server,
                  ...(fleet.executor ? { executorId: fleet.executor } : {}),
                }));
          recordFleetLaunches(origins);
          setPendingLaunchFleet(undefined);
        }
        await Promise.all(response.session_ids.map(id => handleDraftTaskCreated(draft(), id)));
      }
    } catch (error) {
      console.error('Failed to create task:', error);
    } finally {
      setIsSubmitting(false);
    }
  };

  /**
   * The task request the draft launches, with what the launch dialog chose
   * (Extensions, Account rows, fleet target) and the selected spec files.
   */
  const buildTaskData = (): CreateTaskRequest => {
    const selections = AgentSelections();
    const agents = selections.length > 0 ? selectionsToAgents(selections) : draft().agents;
    const repository = selectedRepository();
    if (!repository) {
      throw new Error(format(t`No repository selected`));
    }
    const launchExtensions = pendingLaunchExtensions();
    const fleet = pendingLaunchFleet();
    const taskData = buildDraftTaskRequest({
      prompt: autoSave.prompt(),
      repository,
      branch: selectedBranch(),
      agents,
      // Per-task Extensions from the launch dialog (EX13/EX17), threaded onto the
      // standard create request. buildDraftTaskRequest drops it when empty.
      ...(launchExtensions !== undefined ? { extensions: launchExtensions } : {}),
      // The launch dialog's Account rows (ACCP-AREQ2), per agent.
      accountChoices: pendingAccountChoices(),
      // Self-Hosted-Fleet M14: the server (and executor or required
      // features) the local daemon creates the task on.
      ...(fleet !== undefined ? { fleet } : {}),
    });

    // Include selected spec file paths as context files
    const contextFiles = specSuggestionsVm.selectedFilePaths;
    if (contextFiles.length > 0) {
      taskData.contextFiles = contextFiles;
    }
    return taskData;
  };

  /** Stashes what the launch dialog chose, for the next launch or schedule. */
  const stashLaunchOptions = (options: LaunchOptions) => {
    setPendingLaunchExtensions(options.extensions);
    setPendingAccountChoices(options.accountChoices);
    setPendingLaunchFleet(
      options.fleetServer
        ? {
            server: options.fleetServer,
            ...(options.fleetExecutor ? { executor: options.fleetExecutor } : {}),
            requires: options.fleetRequires,
          }
        : undefined,
    );
  };

  // POP-29 / PRD § Scheduling sub-section: the Scheduling section's VM (its
  // preview reads `POST /scheduled-tasks/validate-schedule`), and Schedule,
  // which keeps the task the dialog would launch as a scheduled task.
  let navigate: ((path: string) => void) | undefined;
  try {
    navigate = useNavigate();
  } catch {
    navigate = undefined;
  }
  const scheduledTasks = isServer ? undefined : new ScheduledTasksClient({ baseUrl: API_BASE_URL });
  const schedulingVM = scheduledTasks
    ? new SchedulingVM({
        validateSchedule: (req, signal) => scheduledTasks.validateSchedule(req, signal),
        initialTimezone: resolveBrowserTimezone(),
      })
    : undefined;
  const scheduleLaunch = async (options: LaunchOptions): Promise<void> => {
    if (!scheduledTasks || !schedulingVM)
      throw new Error(format(t`Scheduling is not available here.`));
    if (!canSubmit()) {
      markSubmitAttempted();
      throw new Error(
        format(t`Give the task a prompt, a repository, a branch and an agent first.`),
      );
    }
    stashLaunchOptions(options);
    const body = buildScheduledTaskBody({
      prompt: autoSave.prompt(),
      task: buildTaskData(),
      state: schedulingVM.state,
    });
    let created: Record<string, unknown>;
    try {
      created = await scheduledTasks.createScheduledTask(
        body as unknown as Record<string, unknown>,
      );
    } catch (error) {
      const said = (error as { body?: { message?: string; detail?: string; error?: string } })
        ?.body;
      throw new Error(
        said?.message ??
          said?.detail ??
          said?.error ??
          (error instanceof Error ? error.message : String(error)),
      );
    }
    // The draft became the scheduled task: it leaves the feed, and its page opens.
    await removeDraft(draft().id);
    const id = scheduledTaskIdOf(created);
    const path = id ? `/scheduled-tasks/${encodeURIComponent(id)}` : '/scheduled-tasks';
    if (navigate) navigate(path);
    else if (typeof window !== 'undefined') window.location.assign(path);
  };
  const launchScheduling: LaunchSchedulingSource | undefined = schedulingVM
    ? { vm: schedulingVM, onSchedule: scheduleLaunch }
    : undefined;

  /**
   * Apply the launch dialog: capture the per-task Extensions request the dialog
   * assembled (EX13/EX17), then run the standard submit so the created task's
   * `CreateTaskRequest` carries `extensions` through the real create path.
   */
  const applyLaunchOptions = (options: LaunchOptions) => {
    stashLaunchOptions(options);
    void submit();
  };

  // Enter launches through the composer's field (ComposerField's `onSend`,
  // the card's `onSubmit`: PRD "Task Launch Keyboard Shortcuts"); on a form
  // that cannot launch yet it is a submit attempt that reveals what is
  // missing. The keys the field leaves (none the draft needs) end here.
  const handlePromptKeyDown = (_event: KeyboardEvent) => undefined;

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
        specSuggestionsVm.setError(err instanceof Error ? err.message : format(t`Search failed`));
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
    schedulePromptSave: (value: string) => {
      markEdited();
      autoSave.scheduleAutoSave(value);
    },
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
    interaction,
    submit,
    removeDraft: remove,
    launchExtensions: availableExtensions,
    launchFleet,
    launchAccounts,
    launchScheduling,
    applyLaunchOptions,
    specSuggestionsProps,
    autocomplete,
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
