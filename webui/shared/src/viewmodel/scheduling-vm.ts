/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8: WebUI Scheduling sub-section ViewModel.
 *
 * Backs the Scheduling collapsible inside the Launch Options modal.  Owns the
 * cron / timezone / jitter / concurrency / misfire form state plus the
 * debounced next-fires preview driven by
 * =POST /api/v1/scheduled-tasks/validate-schedule=.
 *
 * Pure ViewModel — no framework dependencies, no SolidJS imports.  The View
 * binds onto =get state()= snapshots after each mutation and uses
 * =subscribe(...)= for change notifications.
 *
 * The debouncer is parameterised on a small =Timer= interface so tests can
 * inject =vi.useFakeTimers()=-driven instances without relying on
 * =globalThis.setTimeout=.
 */

import type {
  ScheduleSpec,
  ScheduleTrigger,
  ValidateScheduleRequest,
  ValidateScheduleResponse,
  ValidateScheduleErrorBody,
} from '../services/scheduled-tasks-client.js';
import { format, t } from '../l10n';
import {
  ScheduledTasksAbortError,
  ScheduledTasksClientError,
} from '../services/scheduled-tasks-client.js';

// =============================================================================
// Policy unions (mirrors crates/ah-domain-types/src/scheduled_task.rs).
// =============================================================================

export type ConcurrencyPolicy = 'Allow' | 'Forbid' | 'Replace';

export type MisfirePolicy = { kind: 'RunOnce' } | { kind: 'RunAll'; catch_up_window_secs: number };

// Re-export the trigger union so consumers don't have to reach into the
// service module for the bare trigger.
export type { ScheduleSpec, ScheduleTrigger, ValidateScheduleRequest, ValidateScheduleResponse };

// =============================================================================
// State machine
// =============================================================================

export type PreviewStatus = 'idle' | 'loading' | 'ok' | 'error';

/** Snapshot of the Scheduling sub-section state.  Read-only for view code. */
export interface SchedulingState {
  /** Whether the Scheduling section is enabled (toggles the launch path). */
  enabled: boolean;
  /** Raw cron expression as typed by the user. */
  cronExpression: string;
  /** IANA timezone (e.g. =UTC=, =America/New_York=). */
  timezone: string;
  /** Random jitter applied to each fire, in seconds. */
  jitterSecs: number;
  /** Concurrency policy for overlapping runs. */
  concurrencyPolicy: ConcurrencyPolicy;
  /** Misfire policy controlling catch-up behaviour. */
  misfirePolicy: MisfirePolicy;

  /** Preview state driven by the debounced validate-schedule fetch. */
  previewStatus: PreviewStatus;
  /** ISO-8601 UTC timestamps for the upcoming wall-clock fires. */
  previewNextFires: string[];
  /** Human-readable error string, populated when =previewStatus === 'error'=. */
  previewError: string | undefined;
}

// =============================================================================
// Dependencies
// =============================================================================

/**
 * Minimal timer surface so the debouncer can be driven by =vi.useFakeTimers()=
 * in tests without the VM holding a direct reference to =globalThis.setTimeout=.
 */
export interface SchedulingTimer {
  setTimeout: (callback: () => void, delayMs: number) => unknown;
  clearTimeout: (handle: unknown) => void;
}

export const defaultSchedulingTimer: SchedulingTimer = {
  setTimeout: (cb, delayMs) => globalThis.setTimeout(cb, delayMs),
  clearTimeout: handle => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
};

/** Validator callback contract.  In production this is bound to the REST client. */
export type ValidateScheduleFn = (
  req: ValidateScheduleRequest,
  signal: AbortSignal,
) => Promise<ValidateScheduleResponse>;

/** Configuration for the SchedulingVM. */
export interface SchedulingVMConfig {
  /** Validator (e.g. =ScheduledTasksClient.validateSchedule.bind(client)=). */
  validateSchedule: ValidateScheduleFn;
  /** Debounce window in milliseconds (default: 300 ms). */
  debounceMs?: number;
  /** Number of next fires to request from the validator (default: 5). */
  previewCount?: number;
  /** Timer implementation (default: =globalThis.setTimeout / clearTimeout=). */
  timer?: SchedulingTimer;
  /** Initial timezone (default: =UTC=). */
  initialTimezone?: string;
}

/** Subscriber callback invoked after each mutation. */
export type SchedulingSubscriber = (state: SchedulingState) => void;

// =============================================================================
// Default state
// =============================================================================

const DEFAULT_CONCURRENCY: ConcurrencyPolicy = 'Allow';
const DEFAULT_MISFIRE: MisfirePolicy = { kind: 'RunOnce' };
const DEFAULT_DEBOUNCE_MS = 300;
const DEFAULT_PREVIEW_COUNT = 5;

function makeInitialState(timezone: string): SchedulingState {
  return {
    enabled: false,
    cronExpression: '',
    timezone,
    jitterSecs: 0,
    concurrencyPolicy: DEFAULT_CONCURRENCY,
    misfirePolicy: DEFAULT_MISFIRE,
    previewStatus: 'idle',
    previewNextFires: [],
    previewError: undefined,
  };
}

// =============================================================================
// ViewModel
// =============================================================================

/**
 * SchedulingVM owns the state machine for the Launch Options modal's
 * Scheduling sub-section.  See module-level docs for the wiring contract.
 */
export class SchedulingVM {
  private _state: SchedulingState;
  private readonly _validateSchedule: ValidateScheduleFn;
  private readonly _debounceMs: number;
  private readonly _previewCount: number;
  private readonly _timer: SchedulingTimer;
  private readonly _subscribers: Set<SchedulingSubscriber> = new Set();

  private _timeoutHandle: unknown | null = null;
  private _activeAbort: AbortController | null = null;
  /**
   * Monotonic counter so a stale-but-not-aborted fetch (e.g. a resolved
   * promise racing with state mutations) never overwrites a fresh preview.
   */
  private _requestEpoch: number = 0;

  constructor(config: SchedulingVMConfig) {
    this._validateSchedule = config.validateSchedule;
    this._debounceMs = config.debounceMs ?? DEFAULT_DEBOUNCE_MS;
    this._previewCount = config.previewCount ?? DEFAULT_PREVIEW_COUNT;
    this._timer = config.timer ?? defaultSchedulingTimer;
    this._state = makeInitialState(config.initialTimezone ?? 'UTC');
  }

  // ---------------------------------------------------------------------------
  // State access
  // ---------------------------------------------------------------------------

  /** Returns the current state snapshot (treat as read-only). */
  get state(): SchedulingState {
    return this._state;
  }

  /** Whether the dialog should route submission through the scheduled path. */
  get enabled(): boolean {
    return this._state.enabled;
  }

  subscribe(subscriber: SchedulingSubscriber): () => void {
    this._subscribers.add(subscriber);
    return () => this._subscribers.delete(subscriber);
  }

  private emit(): void {
    for (const subscriber of this._subscribers) {
      subscriber(this._state);
    }
  }

  private update(patch: Partial<SchedulingState>): void {
    this._state = { ...this._state, ...patch };
    this.emit();
  }

  // ---------------------------------------------------------------------------
  // Section toggle
  // ---------------------------------------------------------------------------

  /**
   * Toggles the Scheduling section.  Disabling cancels any pending debounce +
   * in-flight request and resets the preview to =idle=.
   */
  setEnabled(enabled: boolean): void {
    if (this._state.enabled === enabled) {
      return;
    }
    if (!enabled) {
      this.cancelPending();
      this.update({
        enabled,
        previewStatus: 'idle',
        previewNextFires: [],
        previewError: undefined,
      });
    } else {
      this.update({ enabled });
      // If a cron expression is already present, kick the debouncer so the
      // user sees a preview as soon as they enable the section.
      if (this._state.cronExpression.trim().length > 0) {
        this.scheduleValidate();
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Field setters (each kicks the debouncer when relevant).
  // ---------------------------------------------------------------------------

  setCronExpression(value: string): void {
    if (this._state.cronExpression === value) {
      return;
    }
    this.update({ cronExpression: value });
    this.scheduleValidate();
  }

  setTimezone(value: string): void {
    if (this._state.timezone === value) {
      return;
    }
    this.update({ timezone: value });
    this.scheduleValidate();
  }

  setJitterSecs(value: number): void {
    if (this._state.jitterSecs === value) {
      return;
    }
    this.update({ jitterSecs: value });
    this.scheduleValidate();
  }

  setConcurrencyPolicy(value: ConcurrencyPolicy): void {
    if (this._state.concurrencyPolicy === value) {
      return;
    }
    this.update({ concurrencyPolicy: value });
    // Concurrency policy does not affect next-fire computation, so no debounce.
  }

  setMisfirePolicy(value: MisfirePolicy): void {
    this.update({ misfirePolicy: value });
    // Misfire policy is independent of next-fire computation.
  }

  // ---------------------------------------------------------------------------
  // Schedule spec builder
  // ---------------------------------------------------------------------------

  /**
   * Builds a =ScheduleSpec= envelope from the current state.  Used both for
   * preview requests and for the create-scheduled-task submission path.
   */
  buildScheduleSpec(): ScheduleSpec {
    return {
      trigger: { kind: 'cron', expression: this._state.cronExpression },
      timezone: this._state.timezone,
      jitter_secs: this._state.jitterSecs,
    };
  }

  // ---------------------------------------------------------------------------
  // Debouncer
  // ---------------------------------------------------------------------------

  private scheduleValidate(): void {
    if (this._timeoutHandle !== null) {
      this._timer.clearTimeout(this._timeoutHandle);
      this._timeoutHandle = null;
    }
    // Empty cron — clear the preview without firing the request.
    if (this._state.cronExpression.trim().length === 0) {
      this.cancelInFlight();
      this.update({
        previewStatus: 'idle',
        previewNextFires: [],
        previewError: undefined,
      });
      return;
    }
    this._timeoutHandle = this._timer.setTimeout(() => {
      this._timeoutHandle = null;
      void this.runValidate();
    }, this._debounceMs);
  }

  private cancelInFlight(): void {
    if (this._activeAbort) {
      this._activeAbort.abort();
      this._activeAbort = null;
    }
  }

  private cancelPending(): void {
    if (this._timeoutHandle !== null) {
      this._timer.clearTimeout(this._timeoutHandle);
      this._timeoutHandle = null;
    }
    this.cancelInFlight();
  }

  private async runValidate(): Promise<void> {
    this.cancelInFlight();
    const controller = new AbortController();
    this._activeAbort = controller;
    const epoch = ++this._requestEpoch;

    this.update({ previewStatus: 'loading', previewError: undefined });

    const req: ValidateScheduleRequest = {
      schedule: this.buildScheduleSpec(),
      count: this._previewCount,
    };

    try {
      const response = await this._validateSchedule(req, controller.signal);
      if (epoch !== this._requestEpoch) {
        // A newer request superseded us; leave its state machine alone.
        return;
      }
      this._activeAbort = null;
      this.update({
        previewStatus: 'ok',
        previewNextFires: response.next_fires.slice(0, this._previewCount),
        previewError: undefined,
      });
    } catch (err) {
      if (epoch !== this._requestEpoch) {
        return;
      }
      if (err instanceof ScheduledTasksAbortError || controller.signal.aborted) {
        // Aborted — caller already kicked a fresh request.  Leave state alone.
        return;
      }
      this._activeAbort = null;
      const errMessage = formatValidateError(err);
      this.update({
        previewStatus: 'error',
        previewNextFires: [],
        previewError: errMessage,
      });
    }
  }

  // ---------------------------------------------------------------------------
  // Test helpers
  // ---------------------------------------------------------------------------

  /** Returns true if a debounced timeout is currently scheduled. */
  hasPendingDebounce(): boolean {
    return this._timeoutHandle !== null;
  }

  /** Returns true if a validate request is currently in flight. */
  hasInFlightRequest(): boolean {
    return this._activeAbort !== null;
  }
}

// =============================================================================
// Helpers
// =============================================================================

/** The fallback preview error when the validator gave no message of its own. */
function invalidScheduleLabel(): string {
  return format(t`Invalid schedule expression`);
}

function formatValidateError(err: unknown): string {
  if (err instanceof ScheduledTasksClientError) {
    const body: ValidateScheduleErrorBody = err.body;
    if (body.message && body.message.length > 0) {
      return body.message;
    }
    if (body.kind && body.kind.length > 0) {
      return body.kind;
    }
    if (body.error && body.error.length > 0) {
      return body.error;
    }
    const status = err.status;
    return format(
      t({
        comment: 'status: the HTTP status code of the failed request',
      })`Schedule validation failed (HTTP ${status})`,
    );
  }
  if (err instanceof Error) {
    return err.message || invalidScheduleLabel();
  }
  return invalidScheduleLabel();
}

// =============================================================================
// Browser timezone helper
// =============================================================================

/**
 * Returns the browser-resolved IANA timezone, falling back to =UTC= when the
 * runtime does not expose =Intl.DateTimeFormat= (e.g. older test environments).
 */
export function resolveBrowserTimezone(): string {
  try {
    const tz = Intl.DateTimeFormat().resolvedOptions().timeZone;
    if (typeof tz === 'string' && tz.length > 0) {
      return tz;
    }
  } catch {
    // fall through
  }
  return 'UTC';
}
