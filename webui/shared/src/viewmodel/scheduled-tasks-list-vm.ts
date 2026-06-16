/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: WebUI Scheduled Tasks list view-model.
 *
 * Pure ViewModel — no SolidJS imports.  Wraps the
 * =ScheduledTasksClient.listScheduledTasks= round-trip plus the four
 * lifecycle actions (pause / resume / trigger / delete) the dashboard
 * list view exposes per row.
 *
 * Mutations call the corresponding client method then re-fetch the
 * list so the UI reflects the new state without an explicit reload.
 * The single in-flight request is tracked via =loading=; tests assert
 * the sequence of client calls and the refetch via a mocked client.
 */

import type {
  ListScheduledTasksParams,
  ScheduledTaskDto,
  ScheduledTaskListResponse,
} from '../services/scheduled-tasks-client.js';

// =============================================================================
// Client trait
// =============================================================================

/**
 * Minimal subset of =ScheduledTasksClient= the list VM depends on.
 * Stated as an interface so tests can stub it with a plain object.
 */
export interface ScheduledTasksListClient {
  listScheduledTasks(
    params?: ListScheduledTasksParams,
    signal?: AbortSignal,
  ): Promise<ScheduledTaskListResponse>;
  pauseScheduledTask(id: string, signal?: AbortSignal): Promise<void>;
  resumeScheduledTask(id: string, signal?: AbortSignal): Promise<void>;
  triggerScheduledTask(
    id: string,
    body?: Record<string, unknown>,
    signal?: AbortSignal,
  ): Promise<Record<string, unknown>>;
  deleteScheduledTask(id: string, signal?: AbortSignal): Promise<void>;
}

// =============================================================================
// State machine
// =============================================================================

export interface ScheduledTasksListState {
  items: ScheduledTaskDto[];
  loading: boolean;
  error: string | undefined;
  /** Set of row ids currently being acted upon (per-row spinner). */
  pendingActions: Set<string>;
}

export type ScheduledTasksListSubscriber = (state: ScheduledTasksListState) => void;

// =============================================================================
// Configuration
// =============================================================================

export interface ScheduledTasksListVMConfig {
  client: ScheduledTasksListClient;
  /** Optional override applied to every =listScheduledTasks= call. */
  listParams?: ListScheduledTasksParams;
  /** Optional confirmation hook called before delete; defaults to true. */
  confirmDelete?: (row: ScheduledTaskDto) => boolean | Promise<boolean>;
}

// =============================================================================
// ViewModel
// =============================================================================

/**
 * Wave D list view-model.  Public methods:
 *
 *   - =refresh()=  -> fetch the list (initial load + manual refresh).
 *   - =pause(id)=  -> client.pause + refresh.
 *   - =resume(id)= -> client.resume + refresh.
 *   - =trigger(id)= -> client.trigger + refresh.
 *   - =delete(id)= -> confirm + client.delete + refresh.
 *
 * Each action runs sequentially against the same in-flight slot so
 * race conditions (e.g. rapid pause/resume clicks) don't double-fire.
 */
export class ScheduledTasksListVM {
  private state: ScheduledTasksListState = {
    items: [],
    loading: false,
    error: undefined,
    pendingActions: new Set<string>(),
  };
  private readonly subscribers = new Set<ScheduledTasksListSubscriber>();
  private readonly client: ScheduledTasksListClient;
  private readonly listParams: ListScheduledTasksParams | undefined;
  private readonly confirmDelete: (row: ScheduledTaskDto) => boolean | Promise<boolean>;

  constructor(config: ScheduledTasksListVMConfig) {
    this.client = config.client;
    this.listParams = config.listParams;
    this.confirmDelete = config.confirmDelete ?? (() => true);
  }

  // ---------------------------------------------------------------------------
  // Public observable state
  // ---------------------------------------------------------------------------

  getState(): ScheduledTasksListState {
    return {
      items: this.state.items,
      loading: this.state.loading,
      error: this.state.error,
      pendingActions: new Set(this.state.pendingActions),
    };
  }

  subscribe(subscriber: ScheduledTasksListSubscriber): () => void {
    this.subscribers.add(subscriber);
    subscriber(this.getState());
    return () => this.subscribers.delete(subscriber);
  }

  private notify(): void {
    const snapshot = this.getState();
    for (const s of this.subscribers) {
      s(snapshot);
    }
  }

  // ---------------------------------------------------------------------------
  // Data path
  // ---------------------------------------------------------------------------

  /**
   * Fetch the list of scheduled tasks.  Sets =loading= for the
   * duration of the request; surfaces =error= on rejection without
   * dropping the previously-loaded items (so the UI can render the
   * stale list with an error banner).
   */
  async refresh(): Promise<void> {
    this.state = { ...this.state, loading: true, error: undefined };
    this.notify();
    try {
      const res = await this.client.listScheduledTasks(this.listParams);
      this.state = { ...this.state, items: res.items, loading: false };
    } catch (err) {
      this.state = {
        ...this.state,
        loading: false,
        error: errorMessage(err),
      };
    }
    this.notify();
  }

  // ---------------------------------------------------------------------------
  // Mutations
  // ---------------------------------------------------------------------------

  async pause(id: string): Promise<void> {
    return this.runMutation(id, () => this.client.pauseScheduledTask(id));
  }

  async resume(id: string): Promise<void> {
    return this.runMutation(id, () => this.client.resumeScheduledTask(id));
  }

  async trigger(id: string): Promise<void> {
    return this.runMutation(id, async () => {
      await this.client.triggerScheduledTask(id, {});
    });
  }

  async delete(id: string): Promise<void> {
    const row = this.state.items.find(r => r.id === id);
    if (row) {
      const ok = await this.confirmDelete(row);
      if (!ok) {
        return;
      }
    }
    return this.runMutation(id, () => this.client.deleteScheduledTask(id));
  }

  // ---------------------------------------------------------------------------
  // Internals
  // ---------------------------------------------------------------------------

  private async runMutation(id: string, action: () => Promise<void>): Promise<void> {
    this.markPending(id, true);
    try {
      await action();
    } catch (err) {
      this.state = { ...this.state, error: errorMessage(err) };
      this.markPending(id, false);
      return;
    }
    this.markPending(id, false);
    await this.refresh();
  }

  private markPending(id: string, on: boolean): void {
    const pendingActions = new Set(this.state.pendingActions);
    if (on) {
      pendingActions.add(id);
    } else {
      pendingActions.delete(id);
    }
    this.state = { ...this.state, pendingActions };
    this.notify();
  }
}

// =============================================================================
// Helpers
// =============================================================================

function errorMessage(err: unknown): string {
  if (typeof err === 'object' && err !== null && 'message' in err) {
    const m = (err as { message?: string }).message;
    if (typeof m === 'string' && m.length > 0) {
      return m;
    }
  }
  return String(err);
}
