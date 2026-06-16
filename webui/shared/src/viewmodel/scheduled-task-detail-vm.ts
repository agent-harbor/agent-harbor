/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: WebUI Scheduled Tasks detail view-model.
 *
 * Pure ViewModel — no SolidJS imports.  Wraps the
 * =getScheduledTask= + =listRuns= round-trips plus the per-row
 * lifecycle actions surfaced on the detail page (pause / resume /
 * trigger / delete + per-run cancel).
 */

import type {
  ListRunsParams,
  ScheduledTaskDto,
  ScheduledTaskRunDto,
  ScheduledTaskRunListResponse,
} from '../services/scheduled-tasks-client.js';

// =============================================================================
// Client trait
// =============================================================================

export interface ScheduledTasksDetailClient {
  getScheduledTask(id: string, signal?: AbortSignal): Promise<ScheduledTaskDto>;
  listRuns(
    id: string,
    params?: ListRunsParams,
    signal?: AbortSignal,
  ): Promise<ScheduledTaskRunListResponse>;
  pauseScheduledTask(id: string, signal?: AbortSignal): Promise<void>;
  resumeScheduledTask(id: string, signal?: AbortSignal): Promise<void>;
  triggerScheduledTask(
    id: string,
    body?: Record<string, unknown>,
    signal?: AbortSignal,
  ): Promise<Record<string, unknown>>;
  deleteScheduledTask(id: string, signal?: AbortSignal): Promise<void>;
  cancelRun(id: string, runId: string, signal?: AbortSignal): Promise<void>;
}

// =============================================================================
// State machine
// =============================================================================

export interface ScheduledTaskDetailState {
  task: ScheduledTaskDto | undefined;
  runs: ScheduledTaskRunDto[];
  loading: boolean;
  runsLoading: boolean;
  error: string | undefined;
  /** Set of run ids currently being cancelled. */
  pendingRunActions: Set<string>;
}

export type ScheduledTaskDetailSubscriber = (state: ScheduledTaskDetailState) => void;

export interface ScheduledTaskDetailVMConfig {
  client: ScheduledTasksDetailClient;
  /** Id of the task this detail VM is bound to. */
  taskId: string;
  /** Optional override for the runs query (limit, filters, ...). */
  runsParams?: ListRunsParams;
  /** Optional confirmation hook called before delete. */
  confirmDelete?: (task: ScheduledTaskDto) => boolean | Promise<boolean>;
}

// =============================================================================
// ViewModel
// =============================================================================

export class ScheduledTaskDetailVM {
  private state: ScheduledTaskDetailState = {
    task: undefined,
    runs: [],
    loading: false,
    runsLoading: false,
    error: undefined,
    pendingRunActions: new Set<string>(),
  };
  private readonly subscribers = new Set<ScheduledTaskDetailSubscriber>();
  private readonly client: ScheduledTasksDetailClient;
  private readonly taskId: string;
  private readonly runsParams: ListRunsParams | undefined;
  private readonly confirmDelete: (task: ScheduledTaskDto) => boolean | Promise<boolean>;

  constructor(config: ScheduledTaskDetailVMConfig) {
    this.client = config.client;
    this.taskId = config.taskId;
    this.runsParams = config.runsParams;
    this.confirmDelete = config.confirmDelete ?? (() => true);
  }

  getTaskId(): string {
    return this.taskId;
  }

  getState(): ScheduledTaskDetailState {
    return {
      task: this.state.task,
      runs: this.state.runs,
      loading: this.state.loading,
      runsLoading: this.state.runsLoading,
      error: this.state.error,
      pendingRunActions: new Set(this.state.pendingRunActions),
    };
  }

  subscribe(subscriber: ScheduledTaskDetailSubscriber): () => void {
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

  /**
   * Fetch the task row + run history in a single coordinated load.
   * The =loading= flag covers the task fetch; =runsLoading= covers
   * the runs fetch so they can render independently.
   */
  async refresh(): Promise<void> {
    this.state = {
      ...this.state,
      loading: true,
      runsLoading: true,
      error: undefined,
    };
    this.notify();
    const taskPromise = this.client.getScheduledTask(this.taskId);
    const runsPromise = this.client.listRuns(this.taskId, this.runsParams);
    try {
      const task = await taskPromise;
      this.state = { ...this.state, task, loading: false };
      this.notify();
    } catch (err) {
      this.state = { ...this.state, loading: false, error: errorMessage(err) };
      this.notify();
    }
    try {
      const runs = await runsPromise;
      this.state = { ...this.state, runs: runs.items, runsLoading: false };
    } catch (err) {
      this.state = {
        ...this.state,
        runsLoading: false,
        error: this.state.error ?? errorMessage(err),
      };
    }
    this.notify();
  }

  async pause(): Promise<void> {
    return this.runMutation(() => this.client.pauseScheduledTask(this.taskId));
  }

  async resume(): Promise<void> {
    return this.runMutation(() => this.client.resumeScheduledTask(this.taskId));
  }

  async trigger(): Promise<void> {
    return this.runMutation(async () => {
      await this.client.triggerScheduledTask(this.taskId, {});
    });
  }

  async delete(): Promise<void> {
    if (this.state.task) {
      const ok = await this.confirmDelete(this.state.task);
      if (!ok) {
        return;
      }
    }
    return this.runMutation(() => this.client.deleteScheduledTask(this.taskId));
  }

  async cancelRun(runId: string): Promise<void> {
    this.markRunPending(runId, true);
    try {
      await this.client.cancelRun(this.taskId, runId);
    } catch (err) {
      this.state = { ...this.state, error: errorMessage(err) };
      this.markRunPending(runId, false);
      return;
    }
    this.markRunPending(runId, false);
    await this.refresh();
  }

  private async runMutation(action: () => Promise<void>): Promise<void> {
    this.state = { ...this.state, loading: true, error: undefined };
    this.notify();
    try {
      await action();
    } catch (err) {
      this.state = { ...this.state, loading: false, error: errorMessage(err) };
      this.notify();
      return;
    }
    await this.refresh();
  }

  private markRunPending(runId: string, on: boolean): void {
    const pendingRunActions = new Set(this.state.pendingRunActions);
    if (on) {
      pendingRunActions.add(runId);
    } else {
      pendingRunActions.delete(runId);
    }
    this.state = { ...this.state, pendingRunActions };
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
