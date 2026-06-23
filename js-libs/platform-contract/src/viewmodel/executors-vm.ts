/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Executors ViewModel (M11)
 *
 * Pure logic for the managed executors UI: status display, uptime and cost
 * calculations, machine class formatting, and form validation. No framework
 * dependencies -- consumed by SolidJS route components via simple function calls.
 *
 * Pricing follows the platform backend exactly: machine classes carry a
 * per-second rate in whole micro-USD (`perSecondRateMicros`, where
 * 1 cent = 10,000 micro-USD). Cost over a window is therefore
 * `uptimeSeconds * perSecondRateMicros`, which we then render as a dollar
 * amount. Keeping micro-USD as the unit avoids the lossy hourly round-trip the
 * backend deliberately rejects (see `executor_catalog.rs`).
 */

import type {
  MachineClass,
  ManagedExecutor,
  ProvisionExecutorRequest,
} from '@agent-harbor/rest-client';

// =============================================================================
// Types
// =============================================================================

/** Managed executor status values. */
export type ExecutorStatus = 'provisioning' | 'running' | 'stopped' | 'terminated';

/** Tab selection for the executors page. */
export type ExecutorTab = 'active' | 'history';

/** Number of micro-USD in one US cent. */
export const MICROS_PER_CENT = 10_000;

/** Number of micro-USD in one US dollar. */
export const MICROS_PER_DOLLAR = 1_000_000;

// =============================================================================
// Status display
// =============================================================================

/**
 * Returns a Tailwind color token for an executor status badge.
 */
export function getStatusColor(status: ExecutorStatus): string {
  switch (status) {
    case 'provisioning':
      return 'yellow';
    case 'running':
      return 'green';
    case 'stopped':
      return 'gray';
    case 'terminated':
      return 'red';
    default:
      return 'gray';
  }
}

/**
 * Returns a human-readable label for an executor status.
 */
export function getStatusLabel(status: ExecutorStatus): string {
  switch (status) {
    case 'provisioning':
      return 'Provisioning';
    case 'running':
      return 'Running';
    case 'stopped':
      return 'Stopped';
    case 'terminated':
      return 'Terminated';
    default:
      return status;
  }
}

// =============================================================================
// Active / history partitioning
// =============================================================================

/**
 * Whether an executor belongs to the "Active" tab (anything not terminated).
 */
export function isActiveExecutor(executor: Pick<ManagedExecutor, 'status'>): boolean {
  return executor.status !== 'terminated';
}

/**
 * Whether an executor belongs to the "History" tab (terminated).
 */
export function isHistoryExecutor(executor: Pick<ManagedExecutor, 'status'>): boolean {
  return executor.status === 'terminated';
}

// =============================================================================
// Action guards
// =============================================================================

/**
 * Whether the executor can be stopped (only when running).
 */
export function canStop(status: ExecutorStatus): boolean {
  return status === 'running';
}

/**
 * Whether the executor can be started (only when stopped).
 */
export function canStart(status: ExecutorStatus): boolean {
  return status === 'stopped';
}

/**
 * Whether the executor can be terminated (when running or stopped).
 */
export function canTerminate(status: ExecutorStatus): boolean {
  return status === 'running' || status === 'stopped';
}

// =============================================================================
// Uptime & cost calculations
// =============================================================================

/**
 * Computes billable uptime in whole seconds from the provision/terminate
 * timestamps. For a still-running executor the window ends at `now`. Returns 0
 * when the executor was never provisioned (still in `provisioning`).
 *
 * @param provisionedAt ISO 8601 timestamp the executor began running, or null
 * @param terminatedAt  ISO 8601 timestamp the executor terminated, or null
 * @param now           Reference "now" in ms since epoch (defaults to Date.now)
 */
export function uptimeSeconds(
  provisionedAt: string | null,
  terminatedAt: string | null,
  now: number = Date.now(),
): number {
  if (!provisionedAt) return 0;

  const start = new Date(provisionedAt).getTime();
  const end = terminatedAt ? new Date(terminatedAt).getTime() : now;
  const diffMs = Math.max(0, end - start);
  return Math.floor(diffMs / 1000);
}

/**
 * Calculates human-readable uptime from provisioned/terminated timestamps.
 *
 * @returns e.g. "3h 25m" or "—" if not provisioned
 */
export function calculateUptime(
  provisionedAt: string | null,
  terminatedAt: string | null,
  now: number = Date.now(),
): string {
  if (!provisionedAt) return '—';

  const totalMinutes = Math.floor(uptimeSeconds(provisionedAt, terminatedAt, now) / 60);
  const hours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;

  if (hours === 0) return `${minutes}m`;
  return `${hours}h ${minutes}m`;
}

/**
 * Calculates the running cost in micro-USD: `uptimeSeconds * perSecondRateMicros`.
 *
 * This mirrors the backend metering unit exactly (whole micro-USD per second),
 * so the displayed cost reconciles with the invoice line items.
 *
 * @param provisionedAt       ISO 8601 timestamp the executor began running
 * @param perSecondRateMicros Per-second rate in micro-USD (snapshotted on the row)
 * @param terminatedAt        ISO 8601 timestamp the executor terminated, or null
 * @param now                 Reference "now" in ms (defaults to Date.now)
 * @returns Accrued cost in micro-USD
 */
export function calculateRunningCostMicros(
  provisionedAt: string | null,
  perSecondRateMicros: number,
  terminatedAt: string | null,
  now: number = Date.now(),
): number {
  if (!provisionedAt) return 0;
  return uptimeSeconds(provisionedAt, terminatedAt, now) * perSecondRateMicros;
}

// =============================================================================
// Machine class & money formatting
// =============================================================================

/**
 * Formats a machine class specification for display.
 *
 * @example formatMachineClassSpec(mc) => "4 vCPU, 16 GB RAM, 100 GB SSD"
 */
export function formatMachineClassSpec(mc: MachineClass): string {
  return `${mc.vcpus} vCPU, ${mc.ramGb} GB RAM, ${mc.storageGb} GB ${mc.storageType}`;
}

/**
 * Formats a per-second micro-USD rate as an hourly dollar rate for display.
 *
 * The catalog stores per-second micro-USD; humans reason about $/hr, so we
 * convert: `micros/s * 3600 / 1_000_000` dollars per hour.
 *
 * @example formatHourlyRate(139) => "$0.50/hr"  (139 µ$/s ≈ $0.50/hr)
 */
export function formatHourlyRate(perSecondRateMicros: number): string {
  const dollarsPerHour = (perSecondRateMicros * 3600) / MICROS_PER_DOLLAR;
  return `$${dollarsPerHour.toFixed(2)}/hr`;
}

/**
 * Formats a micro-USD amount as a dollar string with cent precision.
 *
 * @example formatMicrosUsd(1_500_000) => "$1.50"
 */
export function formatMicrosUsd(micros: number): string {
  const dollars = micros / MICROS_PER_DOLLAR;
  return `$${dollars.toFixed(2)}`;
}

/**
 * Estimates the cost of running a machine class for a given number of hours,
 * formatted as a dollar string. Used by the provisioning modal cost estimate.
 *
 * @example estimateCost(mc, 1) => "$0.50" for a 139 µ$/s class
 */
export function estimateCost(perSecondRateMicros: number, hours: number): string {
  const micros = perSecondRateMicros * 3600 * hours;
  return formatMicrosUsd(micros);
}

// =============================================================================
// Form validation
// =============================================================================

/**
 * Validates the provision executor form.
 *
 * @returns Record of field names to error messages (empty if valid)
 */
export function validateProvisionForm(data: {
  machineClass: string;
  os: string;
  region: string;
}): Record<string, string> {
  const errors: Record<string, string> = {};

  if (!data.machineClass) {
    errors['machineClass'] = 'Machine class is required';
  }
  if (!data.os) {
    errors['os'] = 'Operating system is required';
  }
  if (!data.region) {
    errors['region'] = 'Region is required';
  }

  return errors;
}

/**
 * Returns the machine class with the given id from a catalog, or undefined.
 */
export function findMachineClass(
  classes: MachineClass[],
  id: string,
): MachineClass | undefined {
  return classes.find((mc) => mc.id === id);
}

// =============================================================================
// REST client surface
// =============================================================================

/**
 * Structural slice of the rest-client used by the executors page. Declaring it
 * here keeps the VM + components decoupled from the concrete `ApiClient` and
 * makes them trivially mockable in tests/Storybook. Every method goes over the
 * browser cookie-session + CSRF transport (`requestWithCookies`) in the real
 * client.
 */
export interface ExecutorApi {
  listMachineClasses(): Promise<MachineClass[]>;
  listExecutors(orgId: string): Promise<ManagedExecutor[]>;
  provisionExecutor(orgId: string, data: ProvisionExecutorRequest): Promise<ManagedExecutor>;
  stopExecutor(orgId: string, executorId: string): Promise<void>;
  startExecutor(orgId: string, executorId: string): Promise<void>;
  terminateExecutor(orgId: string, executorId: string): Promise<void>;
}

/** Extract a user-facing message from an unknown thrown error. */
export function executorErrorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === 'string' && err.length > 0) return err;
  return fallback;
}

// =============================================================================
// Page load state
// =============================================================================

/** Lifecycle of the initial executors-page load. */
export type ExecutorsLoadStatus = 'loading' | 'loaded' | 'error';

/** Immutable snapshot of the loaded executors-page data. */
export interface ExecutorsData {
  status: ExecutorsLoadStatus;
  executors: ManagedExecutor[];
  machineClasses: MachineClass[];
  /** Banner-level load/transport error (empty when none). */
  error: string;
}

/** The initial (loading) executors data state. */
export function initialExecutorsData(): ExecutorsData {
  return { status: 'loading', executors: [], machineClasses: [], error: '' };
}

/**
 * Load the executor list and the machine-class catalog for an org in parallel.
 * Executors are returned newest-first (the backend already orders by
 * `created_at DESC`, but we sort defensively so the UI is order-independent of
 * the transport). On failure the status is `error` and the message is surfaced
 * for a banner. Pure with respect to the injected `api`.
 */
export async function loadExecutors(api: ExecutorApi, orgId: string): Promise<ExecutorsData> {
  try {
    const [executors, machineClasses] = await Promise.all([
      api.listExecutors(orgId),
      api.listMachineClasses(),
    ]);
    return {
      status: 'loaded',
      executors: sortExecutorsNewestFirst(executors),
      machineClasses,
      error: '',
    };
  } catch (err) {
    return {
      status: 'error',
      executors: [],
      machineClasses: [],
      error: executorErrorMessage(err, 'Failed to load executors. Please try again.'),
    };
  }
}

/** Returns executors sorted by creation time, newest first (non-mutating). */
export function sortExecutorsNewestFirst(executors: ManagedExecutor[]): ManagedExecutor[] {
  return [...executors].sort(
    (a, b) => new Date(b.createdAt).getTime() - new Date(a.createdAt).getTime(),
  );
}
