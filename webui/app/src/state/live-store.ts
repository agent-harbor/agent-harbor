/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Effect } from 'effect';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';
import type {
  CreateTaskRequest,
  CreateTaskResponse,
  DraftTask,
  DraftUpdate,
  Session,
  SessionEvent,
} from '~/lib/api';
import { subscribeToSession as subscribeToSessionSSE } from '~/lib/sse-manager';
import { Clock, type TimeoutHandle } from '@agent-harbor/webui-shared/services/clock';
import { ApiClient } from '~/services/api-client';
import {
  type DraftSaveState,
  type FocusState,
  type SessionRecord,
  applyEventToActivity,
  formatActivityRow,
  initialActivityFromRecentEvents,
  isActiveStatus,
} from '@agent-harbor/webui-shared/state/types/index';

/**
 * LiveStore options for configuration.
 */
export interface LiveStoreOptions {
  /**
   * Debounce delay in milliseconds for draft autosave.
   * Default: 500ms
   */
  saveDebounceMs?: number;
}

export type FooterShortcuts = {
  left: string;
  right: string;
};

/**
 * LiveStore manages application state for sessions, drafts, and UI focus.
 *
 * **Architecture Pattern**: This store uses dependency injection via Effect Runtime.
 * All external dependencies (Clock, ApiClient, SSEManager) are accessed through the runtime,
 * making the store fully testable with mock implementations.
 *
 * **Production Usage**:
 * ```typescript
 * import { getLiveRuntime } from '~/services/runtime';
 *
 * const runtime = await getLiveRuntime();
 * const store = new LiveStore(runtime);
 * ```
 *
 * **Test Usage**:
 * ```typescript
 * import { createTestRuntime } from '~/test/TestRuntime';
 *
 * const { runtime, sseControl } = await createTestRuntime({
 *   mockApiClient: { createDraft: vi.fn(), updateDraft: vi.fn() }
 * });
 *
 * const store = new LiveStore(runtime);
 * ```
 */
/**
 * Tenant/project scope for the current page, read from the URL.
 *
 * `refreshSessions`/`refreshDrafts` clear local state and replace it with
 * whatever the server returns, so issuing those fetches *unscoped* silently
 * substituted the default tenant's data for the caller's — which is how a
 * scoped page ended up listing another scope's sessions, and how seeded drafts
 * vanished in favour of a synthesized local draft.
 *
 * The route components already derive the same scope via `useSearchParams`;
 * reading it here keeps the store self-contained so every caller of a refresh
 * cannot forget to pass it. Returns an empty object during SSR (no `window`),
 * where these refreshes do not run.
 */
export function currentRequestScope(): { tenantId?: string; projectId?: string } {
  if (typeof window === 'undefined') return {};
  const params = new URLSearchParams(window.location.search);
  const tenantId = params.get('org_id');
  const projectId = params.get('project_id');
  return {
    ...(tenantId ? { tenantId } : {}),
    ...(projectId ? { projectId } : {}),
  };
}

export class LiveStore {
  private readonly saveDebounceMs: number;
  // Store services directly to avoid Effect Runtime FiberRef complexity
  private readonly clock: Clock;
  private readonly apiClient: ApiClient;

  // Sessions state
  private sessionMap = new Map<string, SessionRecord>();
  private sseUnsubscribers = new Map<string, () => void>();

  // Drafts state
  private drafts = new Map<string, DraftTask>();
  private draftSaveState = new Map<string, DraftSaveState>();
  private draftDebounceTimer = new Map<string, TimeoutHandle>();
  private draftChangeListeners = new Set<() => void>();

  // Focus/UI
  private focus: FocusState = { focusedElement: 'none' };

  /**
   * Creates a new LiveStore instance.
   *
   * IMPORTANT: Due to Effect Runtime FiberRef limitations with Layer.toRuntime(),
   * we pass services directly instead of a runtime. This avoids complex FiberRef issues.
   *
   * @param services - Object containing Clock and ApiClient services
   * @param opts - Optional configuration (debounce timing, etc.)
   */
  constructor(services: { clock: Clock; apiClient: ApiClient }, opts?: LiveStoreOptions) {
    this.saveDebounceMs = opts?.saveDebounceMs ?? 500;
    this.clock = services.clock;
    this.apiClient = services.apiClient;
  }

  // Initialization
  initialize(params: { sessions?: Session[]; drafts?: DraftTask[] }) {
    if (params.sessions) {
      for (const s of params.sessions) {
        const rec: SessionRecord = {
          session: s,
          activity: initialActivityFromRecentEvents(s.recent_events as any),
        };
        this.sessionMap.set(s.id, rec);
      }
    }
    if (params.drafts) {
      for (const d of params.drafts) {
        this.drafts.set(d.id, d);
        this.draftSaveState.set(d.id, { status: 'saved', lastError: null, nextRequestId: 1 });
      }
      this.notifyDraftsChanged();
    }
  }

  // Sessions API
  listSessions(): Session[] {
    return Array.from(this.sessionMap.values())
      .map(r => r.session)
      .sort((a, b) => (a.createdAt < b.createdAt ? 1 : -1));
  }

  getSessionRecord(id: string): SessionRecord | undefined {
    return this.sessionMap.get(id);
  }

  getLiveActivityLines(id: string): string[] {
    const rec = this.sessionMap.get(id);
    if (!rec) return ['', '', ''];
    const lines = rec.activity.rows.flatMap(formatActivityRow).slice(-3);
    while (lines.length < 3) lines.unshift('');
    return lines;
  }

  canStop(id: string): boolean {
    const s = this.sessionMap.get(id)?.session;
    if (!s) return false;
    return ['running', 'queued', 'provisioning', 'paused'].includes(s.status);
  }

  canCancel(id: string): boolean {
    const s = this.sessionMap.get(id)?.session;
    if (!s) return false;
    return ['queued', 'provisioning', 'running', 'paused'].includes(s.status);
  }

  /**
   * Refreshes sessions from the server and updates local state.
   *
   * This method fetches all sessions from the server and replaces the local
   * session state with the fetched data. For each session, activity state
   * is initialized from recent events.
   *
   * Following M2.2 pattern, this method returns an Effect for the caller to execute.
   *
   * @returns Effect that completes when sessions are refreshed
   */
  refreshSessions(
    params: { perPage?: number; status?: string } = {},
  ): Effect.Effect<number, Error> {
    return Effect.gen(this, function* () {
      // Fetch sessions from API, scoped to the current page (see
      // `currentRequestScope`) — this clears and replaces local state, so an
      // unscoped read would substitute the default tenant's sessions. The
      // newest `perPage` sessions (with `status`, only those) are kept; the
      // server's total says how many there are in all.
      const response = yield* this.apiClient.listSessions({
        perPage: params.perPage ?? 50,
        ...(params.status ? { status: params.status } : {}),
        ...currentRequestScope(),
      });

      // Clear existing sessions state
      this.sessionMap.clear();

      // Update with fetched sessions
      for (const session of response.items) {
        const rec: SessionRecord = {
          session,
          activity: initialActivityFromRecentEvents(session.recent_events as any),
        };
        this.sessionMap.set(session.id, rec);
      }
      return response.total ?? response.items.length;
    });
  }

  /**
   * Stops a running session.
   *
   * This method calls the API to stop a session and updates the local session
   * status to 'paused' or appropriate status. The actual status will be confirmed
   * via SSE events if the session is being tracked.
   *
   * Following M2.2 pattern, this method returns an Effect for the caller to execute.
   *
   * @param sessionId - Session ID to stop
   * @returns Effect that completes when session is stopped
   */
  stopSession(sessionId: string): Effect.Effect<void, Error> {
    return Effect.gen(this, function* () {
      // Call API to stop session
      yield* this.apiClient.stopSession(sessionId);

      // Update local session status optimistically
      const rec = this.sessionMap.get(sessionId);
      if (rec) {
        rec.session = { ...rec.session, status: 'stopping' };
        this.sessionMap.set(sessionId, rec);
      }
    });
  }

  /**
   * Cancels a session.
   *
   * This method calls the API to cancel a session, updates the local session
   * status to 'cancelled', and unsubscribes from SSE for that session if active.
   *
   * Following M2.2 pattern, this method returns an Effect for the caller to execute.
   *
   * @param sessionId - Session ID to cancel
   * @returns Effect that completes when session is cancelled
   */
  cancelSession(sessionId: string): Effect.Effect<void, Error> {
    return Effect.gen(this, function* () {
      // Call API to cancel session
      yield* this.apiClient.cancelSession(sessionId);

      // Update local session status
      const rec = this.sessionMap.get(sessionId);
      if (rec) {
        rec.session = { ...rec.session, status: 'cancelled' };
        this.sessionMap.set(sessionId, rec);
      }

      // Unsubscribe from SSE for this session
      const unsub = this.sseUnsubscribers.get(sessionId);
      if (unsub) {
        unsub();
        this.sseUnsubscribers.delete(sessionId);
      }
    });
  }

  subscribeSessionLive(sessionId: string): () => void {
    const rec = this.sessionMap.get(sessionId);
    if (!rec) return () => {};
    if (!isActiveStatus(rec.session.status)) return () => {};

    if (!this.sseUnsubscribers.has(sessionId)) {
      // Use the simpler callback-based SSE manager directly
      // This avoids Effect Runtime FiberRef issues that occur with stream-based approach
      // TODO: Migrate to Effect SSEManager in future milestone once FiberRef issues are resolved
      const unsubscribe = subscribeToSessionSSE(sessionId, (event: SessionEvent) => {
        this.applySessionEvent(sessionId, event);
      });
      this.sseUnsubscribers.set(sessionId, unsubscribe);
    }
    return () => {
      const unsub = this.sseUnsubscribers.get(sessionId);
      if (unsub) {
        unsub();
        this.sseUnsubscribers.delete(sessionId);
      }
    };
  }

  private applySessionEvent(sessionId: string, event: SessionEvent) {
    const rec = this.sessionMap.get(sessionId);
    if (!rec) return;

    // Handle status events separately
    if (event.type === 'status') {
      rec.session = { ...rec.session, status: (event as any).status };
      return;
    }

    // Apply event to activity state using pure function
    rec.activity = applyEventToActivity(rec.activity, event);
    this.sessionMap.set(sessionId, rec);
  }

  // Drafts API
  listDrafts(): DraftTask[] {
    return Array.from(this.drafts.values());
  }

  getDraft(id: string): DraftTask | undefined {
    return this.drafts.get(id);
  }

  getDraftSaveState(id: string): DraftSaveState | undefined {
    return this.draftSaveState.get(id);
  }

  /**
   * Subscribes to changes in the draft collection.
   *
   * LiveStore intentionally keeps its data structures independent from any UI
   * framework. Consumers such as SolidJS contexts still need an explicit edge
   * that invalidates their derived state whenever this plain Map changes.
   */
  subscribeDraftChanges(listener: () => void): () => void {
    this.draftChangeListeners.add(listener);
    return () => {
      this.draftChangeListeners.delete(listener);
    };
  }

  private notifyDraftsChanged(): void {
    for (const listener of this.draftChangeListeners) {
      listener();
    }
  }

  createDraft(
    draft: Omit<DraftTask, 'id' | 'createdAt' | 'updatedAt'> & { id?: string },
  ): Effect.Effect<DraftTask, Error> {
    // Use ApiClient service
    return Effect.gen(this, function* () {
      const created = yield* this.apiClient.createDraft({
        prompt: draft.prompt,
        repo: draft.repo,
        agents: draft.agents,
        runtime: draft.runtime,
        delivery: draft.delivery,
      });

      this.drafts.set(created.id, created);
      this.draftSaveState.set(created.id, {
        status: 'saved',
        lastError: null,
        nextRequestId: 1,
      });
      this.notifyDraftsChanged();

      return created;
    });
  }

  /**
   * Updates a draft's local state and schedules a debounced save to the server.
   *
   * This method is **purely synchronous** for immediate UI updates - it only updates
   * local state and registers a timer. The actual async save operation is executed
   * later when the debounce timer fires.
   *
   * **Architectural Pattern - Effect Execution at Event Boundaries:**
   *
   * The setTimeout callback represents an **event boundary** where Effect execution
   * occurs. This is an acceptable pattern in Effect.ts architecture because:
   *
   * 1. Event callbacks (timers, DOM events, etc.) are natural "edges" of the system
   * 2. The Effect execution is isolated to the callback - it doesn't leak into caller logic
   * 3. The debounced save is an internal implementation detail, not exposed to callers
   * 4. Alternative patterns (returning Effects to callers) would break the synchronous
   *    API contract needed for immediate UI updates and test determinism
   *
   * This pattern follows the principle: "Effects should be executed at system boundaries"
   * where timer callbacks qualify as boundaries in event-driven architectures.
   *
   * @param id - The draft ID to update
   * @param updates - Partial draft updates to apply
   */
  updateDraftLocal(id: string, updates: Partial<DraftUpdate>) {
    const d = this.drafts.get(id);
    if (!d) return;

    // Get current time from Clock service
    const now = Effect.runSync(this.clock.now);

    const updated: DraftTask = {
      ...d,
      ...(updates as any),
      updatedAt: new Date(now).toISOString(),
    };
    this.drafts.set(id, updated);
    const save = this.draftSaveState.get(id) ?? { status: 'unsaved', nextRequestId: 1 };
    save.status = 'unsaved';
    save.lastError = null;
    // Invalidate any in-flight request so its eventual response is ignored
    if (save.inFlightRequestId !== undefined) {
      delete save.inFlightRequestId;
    }
    this.draftSaveState.set(id, save);

    // Clear existing timeout using Clock service
    const existingTimer = this.draftDebounceTimer.get(id);
    if (existingTimer) {
      Effect.runSync(this.clock.clearTimeout(existingTimer));
    }

    // Schedule new timeout using Clock service
    // The callback executes flushDraftSaveSync at the timer event boundary (an "edge")
    const timer = Effect.runSync(
      this.clock.setTimeout(() => {
        this.flushDraftSaveSync(id);
      }, this.saveDebounceMs),
    );
    this.draftDebounceTimer.set(id, timer);
    this.notifyDraftsChanged();
  }

  /**
   * Executes the draft save Effect at an event boundary (timer callback).
   *
   * **Effect Execution Edge:**
   * This method is called from setTimeout callbacks, which are considered acceptable
   * "edges" for Effect execution in event-driven architectures. The Effect.runPromise
   * call here is isolated to the event handler and doesn't leak into business logic.
   *
   * The flushDraftSave Effect handles all save logic including state management and
   * error handling, keeping the async complexity contained.
   *
   * @param id - The draft ID to save
   */
  private flushDraftSaveSync(id: string): void {
    // Execute Effect at event boundary (timer callback edge)
    // This is an acceptable pattern: timer callbacks are system edges where Effect
    // execution is unavoidable for auto-save functionality. Alternative patterns
    // (returning Effects to callers) would break the debounced autosave contract.
    void Effect.runPromise(this.getDraftSaveEffect(id));
  }

  /**
   * Returns an Effect that saves a draft to the server.
   *
   * **Public API for Effect Composition:**
   * This method exposes the save operation as an Effect, allowing callers to compose
   * it with other Effects or execute it explicitly at their call sites. This follows
   * the Effect.ts architectural pattern of returning Effects from methods.
   *
   * For automatic debounced saves, use `updateDraftLocal()` which schedules this
   * Effect to execute after the debounce period.
   *
   * @param id - The draft ID to save
   * @returns Effect that performs the draft save operation
   */
  getDraftSaveEffect(id: string): Effect.Effect<void, never> {
    return this.flushDraftSave(id);
  }

  /**
   * Removes a draft from local state and deletes it from the server.
   *
   * This method removes the draft from the local state Map, clears any pending
   * debounce timer, and calls the API to delete the draft from the server.
   *
   * Following M2.2 pattern, this method returns an Effect for the caller to execute.
   *
   * @param id - The draft ID to remove
   * @returns Effect that completes when draft is removed
   */
  removeDraft(id: string): Effect.Effect<void, Error> {
    return Effect.gen(this, function* () {
      // Clear any pending debounce timer
      const existingTimer = this.draftDebounceTimer.get(id);
      if (existingTimer) {
        yield* this.clock.clearTimeout(existingTimer);
        this.draftDebounceTimer.delete(id);
      }

      // Call API to delete draft
      yield* this.apiClient.deleteDraft(id);

      // Remove from local state
      this.drafts.delete(id);
      this.draftSaveState.delete(id);
      this.notifyDraftsChanged();
    });
  }

  /**
   * Creates a task from a draft and automatically removes the draft after success.
   *
   * This method calls the API to create a task with the provided data, then
   * automatically removes the draft from local state upon successful creation.
   *
   * Following M2.2 pattern, this method returns an Effect for the caller to execute.
   *
   * @param draftId - The draft ID to remove after task creation
   * @param taskData - The task creation request data
   * @returns Effect that yields task creation response with session IDs
   */
  createTask(
    draftId: string,
    taskData: CreateTaskRequest,
  ): Effect.Effect<CreateTaskResponse, Error> {
    return Effect.gen(this, function* () {
      // Create the task via API. A task started here arrived on the WebUI
      // channel, so its feedback requests return to the WebUI
      // (specs/Communication-Channels.md § "Channel Symmetry").
      const response = yield* this.apiClient.createTask({
        ...taskData,
        origin: taskData.origin ?? { channel: 'webui' },
      });

      // Automatically remove the draft after successful task creation
      yield* this.removeDraft(draftId);

      return response;
    });
  }

  /**
   * Refreshes drafts from the server and updates local state.
   *
   * This method fetches all drafts from the server and replaces the local
   * state with the fetched data. Draft save states are updated to 'saved'
   * for all fetched drafts.
   *
   * Following M2.2 pattern, this method returns an Effect for the caller to execute.
   *
   * @returns Effect that completes when drafts are refreshed
   */
  refreshDrafts(): Effect.Effect<void, Error> {
    return Effect.gen(this, function* () {
      // Fetch drafts from API, scoped to the current page (see
      // `currentRequestScope`) — this clears and replaces local state, so an
      // unscoped read would substitute the default tenant's drafts.
      const response = yield* this.apiClient.listDrafts(currentRequestScope());

      // Clear existing state
      this.drafts.clear();
      this.draftSaveState.clear();

      // Update with fetched drafts
      for (const draft of response.items) {
        this.drafts.set(draft.id, draft);
        this.draftSaveState.set(draft.id, {
          status: 'saved',
          lastError: null,
          nextRequestId: 1,
        });
      }
      this.notifyDraftsChanged();
    });
  }

  private flushDraftSave(id: string): Effect.Effect<void, never> {
    this.draftDebounceTimer.delete(id);
    const draft = this.drafts.get(id);
    if (!draft) return Effect.void;

    const state = this.draftSaveState.get(id) ?? { status: 'unsaved', nextRequestId: 1 };
    const requestId = state.nextRequestId++;
    state.status = 'saving';
    state.inFlightRequestId = requestId;
    this.draftSaveState.set(id, state);

    // Use ApiClient service
    const program = Effect.gen(this, function* () {
      const res = yield* this.apiClient.updateDraft(id, {
        prompt: draft.prompt,
        repo: draft.repo,
        agents: draft.agents,
        runtime: draft.runtime,
        delivery: draft.delivery,
      });

      const current = this.draftSaveState.get(id);
      if (!current) return;

      // If a newer save was started, ignore this response
      if (current.inFlightRequestId !== requestId) {
        return;
      }

      // Merge server-updated fields
      this.drafts.set(id, res);

      // If no new local edits happened, mark as saved
      current.status = 'saved';
      delete current.inFlightRequestId;
      current.lastError = null;
      this.draftSaveState.set(id, current);
      this.notifyDraftsChanged();
    });

    // Handle errors by catching them and updating state
    return Effect.catchAll(program, (err: any) =>
      Effect.sync(() => {
        const current = this.draftSaveState.get(id) ?? { status: 'unsaved', nextRequestId: 1 };
        // Only mark error if this response pertains to the latest in-flight request
        if (current.inFlightRequestId === requestId) {
          current.status = 'error';
          current.lastError = err?.message || format(t`Failed to save draft`);
          delete current.inFlightRequestId;
          this.draftSaveState.set(id, current);
        }
      }),
    );
  }

  // UI/Focus and footer shortcuts
  setDraftFocus(draftId: string, agentCount?: number) {
    this.focus = {
      focusedElement: 'draft-textarea',
      focusedDraftId: draftId,
      ...(agentCount !== undefined ? { focusedDraftAgentCount: agentCount } : {}),
    };
  }

  setSessionFocus(sessionId: string) {
    this.focus = { focusedElement: 'session-card', focusedSessionId: sessionId };
  }

  /**
   * Switch focus to a modal. While a modal is focused the footer shows
   * the modal-specific shortcut hints (`Esc Cancel • Tab Next`) instead
   * of the dashboard navigation hints. Call `clearFocus()` to release.
   */
  setModalFocus(modalId: string) {
    this.focus = { focusedElement: 'modal', focusedModalId: modalId };
  }

  clearFocus() {
    this.focus = { focusedElement: 'none' };
  }

  getFocusState(): FocusState {
    return this.focus;
  }

  getFooterShortcuts(): FooterShortcuts {
    if (this.focus.focusedElement === 'draft-textarea') {
      const count = this.focus.focusedDraftAgentCount ?? 1;
      return {
        left: format(
          tn(
            'Enter Launch Agent • Shift+Enter New Line • Tab Next Field',
            'Enter Launch Agent(s) • Shift+Enter New Line • Tab Next Field',
            { count },
          ),
        ),
        right: format(t`New Task`),
      };
    }
    if (this.focus.focusedElement === 'session-card') {
      return {
        left: format(
          t({
            comment: 'Footer keyboard hints: keep the key names (↑↓, Enter) as they are',
          })`↑↓ Navigate • Enter Review Session Details`,
        ),
        right: format(t`New Task`),
      };
    }
    if (this.focus.focusedElement === 'modal') {
      return {
        left: format(
          t({
            comment: 'Footer keyboard hints: keep the key names (Esc, Tab) as they are',
          })`Esc Cancel • Tab Next`,
        ),
        right: format(t`New Task`),
      };
    }
    return {
      left: format(
        t({
          comment: 'Footer keyboard hints: keep the key names (↑↓, Enter) as they are',
        })`↑↓ Navigate • Enter Select Task`,
      ),
      right: format(t`New Task`),
    };
  }
}

/**
 * Creates a single-flight provider for a LiveStore initializer.
 *
 * Concurrent callers share the same initialization promise. A successful
 * store is cached permanently, while a failed attempt is cleared so a later
 * application mount can recover.
 */
export function createLiveStoreProvider(
  initialize: (options?: LiveStoreOptions) => Promise<LiveStore>,
): (options?: LiveStoreOptions) => Promise<LiveStore> {
  let store: LiveStore | undefined;
  let initialization: Promise<LiveStore> | undefined;

  return async options => {
    if (store) {
      return store;
    }

    if (!initialization) {
      initialization = initialize(options)
        .then(initialized => {
          store = initialized;
          return initialized;
        })
        .catch(error => {
          // Initialization performed no user mutation. Clear only this failed
          // single-flight attempt so a future application mount can recover.
          initialization = undefined;
          throw error;
        });
    }

    return initialization;
  };
}

const getDefaultLiveStore = createLiveStoreProvider(async options => {
  // Dynamically import to avoid circular dependencies
  const { getLiveRuntime } = await import('~/services/runtime');
  const runtime = await getLiveRuntime();

  // Extract services from runtime
  const extractProgram = Effect.gen(function* () {
    const clock = yield* Clock;
    const apiClient = yield* ApiClient;
    return { clock, apiClient };
  });

  const services = await Effect.runPromise(Effect.provide(extractProgram, runtime));
  return new LiveStore(services, options);
});

/**
 * Gets or creates the singleton LiveStore instance for production use.
 *
 * This function lazily creates a LiveStore instance with live services
 * (production implementations). The instance is cached and reused across the application.
 *
 * For tests, create LiveStore instances directly with createTestRuntime().
 *
 * @param options - Optional configuration for the store
 * @returns Promise resolving to the LiveStore instance
 */
export async function getLiveStore(options?: LiveStoreOptions): Promise<LiveStore> {
  return getDefaultLiveStore(options);
}
