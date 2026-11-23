/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * QuotaEditor Component
 *
 * Allows editing tenant resource quotas with validation.
 * Supports unlimited values (null) and provides helpful formatting
 * for byte values.
 */

import { createSignal, Show, onMount } from 'solid-js';
import type { Quotas, QuotasRequest } from '~/services/admin/types';
import { adminApiClient, AdminApiError } from '~/services/admin/api';

export interface QuotaEditorProps {
  /** Tenant ID */
  tenantId: string;
  /** Initial quotas data (for SSR) */
  initialData?: Quotas;
  /** Callback after successful update */
  onUpdate?: (quotas: Quotas) => void;
}

/**
 * A quota as the editor's input value: exact enough to parse back
 * (`parseStorageValue`), up to two decimals (`1.5 GB`, `512 MB`). Not a
 * display format: displays use `formatBytes` (webui-shared lib/pipe-bytes.ts).
 */
function quotaInputValue(bytes: number): string {
  if (bytes === 0) return '0 B';
  const k = 1024;
  const sizes = ['B', 'KB', 'MB', 'GB', 'TB'];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return `${parseFloat((bytes / Math.pow(k, i)).toFixed(2))} ${sizes[i]}`;
}

/**
 * Unit multipliers for storage conversion.
 * Used to parse human-readable storage values like 1GB, 500MB, 1.5TB, etc.
 */
const STORAGE_MULTIPLIERS = {
  B: 1,
  KB: 1024,
  MB: 1024 * 1024,
  GB: 1024 * 1024 * 1024,
  TB: 1024 * 1024 * 1024 * 1024,
} as const;

type StorageUnit = keyof typeof STORAGE_MULTIPLIERS;

function parseStorageValue(value: string): number | null {
  const trimmed = value.trim().toUpperCase();
  if (!trimmed) return null;

  const match = trimmed.match(/^([\d.]+)\s*(B|KB|MB|GB|TB)?$/);
  if (!match) return null;

  // match[1] is always defined when the regex matches
  const numStr = match[1];
  if (numStr === undefined) return null;
  const num = parseFloat(numStr);
  if (isNaN(num)) return null;

  const unit: StorageUnit = (match[2] as StorageUnit | undefined) ?? 'B';
  const multiplier = STORAGE_MULTIPLIERS[unit];
  return Math.floor(num * multiplier);
}

export function QuotaEditor(props: QuotaEditorProps) {
  const [quotas, setQuotas] = createSignal<Quotas | null>(props.initialData ?? null);
  const [loading, setLoading] = createSignal(!props.initialData);
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [success, setSuccess] = createSignal(false);

  // Form state - use strings for inputs, including "unlimited"
  const [maxRequestsPerDay, setMaxRequestsPerDay] = createSignal('');
  const [maxStorageBytes, setMaxStorageBytes] = createSignal('');
  const [maxConcurrentSessions, setMaxConcurrentSessions] = createSignal('');
  const [maxExecutors, setMaxExecutors] = createSignal('');

  // Track if unlimited checkboxes are checked
  const [unlimitedRequests, setUnlimitedRequests] = createSignal(true);
  const [unlimitedStorage, setUnlimitedStorage] = createSignal(true);
  const [unlimitedSessions, setUnlimitedSessions] = createSignal(true);
  const [unlimitedExecutors, setUnlimitedExecutors] = createSignal(true);

  /**
   * Fetch quotas from the API.
   */
  async function fetchQuotas() {
    setLoading(true);
    setError(null);

    try {
      const data = await adminApiClient.getQuotas(props.tenantId);
      setQuotas(data);
      initializeForm(data);
    } catch (err) {
      console.error('Failed to fetch quotas:', err);
      setError(err instanceof Error ? err.message : 'Failed to load quotas');
    } finally {
      setLoading(false);
    }
  }

  /**
   * Initialize form values from quotas data.
   */
  function initializeForm(data: Quotas) {
    if (data.max_requests_per_day !== undefined) {
      setMaxRequestsPerDay(data.max_requests_per_day.toString());
      setUnlimitedRequests(false);
    } else {
      setMaxRequestsPerDay('');
      setUnlimitedRequests(true);
    }

    if (data.max_storage_bytes !== undefined) {
      setMaxStorageBytes(quotaInputValue(data.max_storage_bytes));
      setUnlimitedStorage(false);
    } else {
      setMaxStorageBytes('');
      setUnlimitedStorage(true);
    }

    if (data.max_concurrent_sessions !== undefined) {
      setMaxConcurrentSessions(data.max_concurrent_sessions.toString());
      setUnlimitedSessions(false);
    } else {
      setMaxConcurrentSessions('');
      setUnlimitedSessions(true);
    }

    if (data.max_executors !== undefined) {
      setMaxExecutors(data.max_executors.toString());
      setUnlimitedExecutors(false);
    } else {
      setMaxExecutors('');
      setUnlimitedExecutors(true);
    }
  }

  // Load quotas on mount
  onMount(() => {
    if (!props.initialData) {
      void fetchQuotas();
    } else {
      initializeForm(props.initialData);
    }
  });

  /**
   * Validate form values.
   */
  function validateForm(): string | null {
    if (!unlimitedRequests()) {
      const value = parseInt(maxRequestsPerDay(), 10);
      if (isNaN(value) || value < 0) {
        return 'Max requests per day must be a non-negative number';
      }
    }

    if (!unlimitedStorage()) {
      const value = parseStorageValue(maxStorageBytes());
      if (value === null || value < 0) {
        return 'Invalid storage value. Use format like "10GB" or "500MB"';
      }
    }

    if (!unlimitedSessions()) {
      const value = parseInt(maxConcurrentSessions(), 10);
      if (isNaN(value) || value < 0) {
        return 'Max concurrent sessions must be a non-negative number';
      }
    }

    if (!unlimitedExecutors()) {
      const value = parseInt(maxExecutors(), 10);
      if (isNaN(value) || value < 0) {
        return 'Max executors must be a non-negative number';
      }
    }

    return null;
  }

  /**
   * Save quotas.
   */
  async function handleSubmit(e: Event) {
    e.preventDefault();

    const validationError = validateForm();
    if (validationError) {
      setError(validationError);
      return;
    }

    setSaving(true);
    setError(null);
    setSuccess(false);

    try {
      // Build request object conditionally to satisfy exactOptionalPropertyTypes
      const request: QuotasRequest = {};
      if (!unlimitedRequests()) {
        request.max_requests_per_day = parseInt(maxRequestsPerDay(), 10);
      }
      if (!unlimitedStorage()) {
        const storageBytes = parseStorageValue(maxStorageBytes());
        if (storageBytes !== null) {
          request.max_storage_bytes = storageBytes;
        }
      }
      if (!unlimitedSessions()) {
        request.max_concurrent_sessions = parseInt(maxConcurrentSessions(), 10);
      }
      if (!unlimitedExecutors()) {
        request.max_executors = parseInt(maxExecutors(), 10);
      }

      const updated = await adminApiClient.updateQuotas(props.tenantId, request);
      setQuotas(updated);
      setSuccess(true);
      props.onUpdate?.(updated);

      // Clear success message after 3 seconds
      setTimeout(() => setSuccess(false), 3000);
    } catch (err) {
      console.error('Failed to update quotas:', err);
      if (err instanceof AdminApiError) {
        setError(err.message);
      } else {
        setError(err instanceof Error ? err.message : 'Failed to update quotas');
      }
    } finally {
      setSaving(false);
    }
  }

  /**
   * Reset form to current values.
   */
  function handleReset() {
    const current = quotas();
    if (current) {
      initializeForm(current);
    }
    setError(null);
    setSuccess(false);
  }

  return (
    <div class="space-y-6">
      {/* Header */}
      <div>
        <h2 class="text-lg font-medium text-heading">Resource Quotas</h2>
        <p class="mt-1 text-sm text-secondary">
          Configure resource limits for this tenant. Leave unchecked for unlimited.
        </p>
      </div>

      {/* Error Message */}
      <Show when={error()}>
        <div
          class="rounded-lg border border-red-500/30 bg-red-900/20 p-4 text-sm text-red-400"
          role="alert"
        >
          {error()}
        </div>
      </Show>

      {/* Success Message */}
      <Show when={success()}>
        <div
          class="rounded-lg border border-green-500/30 bg-green-900/20 p-4 text-sm text-green-400"
          role="status"
        >
          Quotas updated successfully!
        </div>
      </Show>

      {/* Loading State */}
      <Show when={loading()}>
        <div class="flex items-center justify-center py-8">
          <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
          <span class="ml-2 text-secondary">Loading quotas...</span>
        </div>
      </Show>

      {/* Quota Form */}
      <Show when={!loading()}>
        <form onSubmit={handleSubmit} class="space-y-6">
          <div class="rounded-lg border border-bdr-subtle bg-surface-overlay p-6">
            <div class="space-y-6">
              {/* Max Requests Per Day */}
              <div class="space-y-2">
                <div class="flex items-center justify-between">
                  <label class="block text-sm font-medium text-primary">Max Requests Per Day</label>
                  <label class="flex items-center space-x-2 text-sm text-secondary">
                    <input
                      type="checkbox"
                      checked={unlimitedRequests()}
                      onChange={e => setUnlimitedRequests(e.currentTarget.checked)}
                      class="rounded border-bdr text-brand focus:ring-brand"
                    />
                    <span>Unlimited</span>
                  </label>
                </div>
                <input
                  type="number"
                  value={maxRequestsPerDay()}
                  onInput={e => setMaxRequestsPerDay(e.currentTarget.value)}
                  disabled={unlimitedRequests()}
                  min="0"
                  placeholder="e.g., 10000"
                  class="block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 shadow-sm focus:border-brand focus:outline-none focus:ring-1 focus:ring-brand disabled:bg-surface-hover/50 disabled:text-muted"
                />
                <p class="text-xs text-secondary">
                  Maximum number of API requests allowed per day (UTC).
                </p>
              </div>

              {/* Max Storage */}
              <div class="space-y-2">
                <div class="flex items-center justify-between">
                  <label class="block text-sm font-medium text-primary">Max Storage</label>
                  <label class="flex items-center space-x-2 text-sm text-secondary">
                    <input
                      type="checkbox"
                      checked={unlimitedStorage()}
                      onChange={e => setUnlimitedStorage(e.currentTarget.checked)}
                      class="rounded border-bdr text-brand focus:ring-brand"
                    />
                    <span>Unlimited</span>
                  </label>
                </div>
                <input
                  type="text"
                  value={maxStorageBytes()}
                  onInput={e => setMaxStorageBytes(e.currentTarget.value)}
                  disabled={unlimitedStorage()}
                  placeholder="e.g., 10GB, 500MB"
                  class="block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 shadow-sm focus:border-brand focus:outline-none focus:ring-1 focus:ring-brand disabled:bg-surface-hover/50 disabled:text-muted"
                />
                <p class="text-xs text-secondary">
                  Maximum storage quota. Use units like KB, MB, GB, or TB.
                </p>
              </div>

              {/* Max Concurrent Sessions */}
              <div class="space-y-2">
                <div class="flex items-center justify-between">
                  <label class="block text-sm font-medium text-primary">
                    Max Concurrent Sessions
                  </label>
                  <label class="flex items-center space-x-2 text-sm text-secondary">
                    <input
                      type="checkbox"
                      checked={unlimitedSessions()}
                      onChange={e => setUnlimitedSessions(e.currentTarget.checked)}
                      class="rounded border-bdr text-brand focus:ring-brand"
                    />
                    <span>Unlimited</span>
                  </label>
                </div>
                <input
                  type="number"
                  value={maxConcurrentSessions()}
                  onInput={e => setMaxConcurrentSessions(e.currentTarget.value)}
                  disabled={unlimitedSessions()}
                  min="0"
                  placeholder="e.g., 5"
                  class="block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 shadow-sm focus:border-brand focus:outline-none focus:ring-1 focus:ring-brand disabled:bg-surface-hover/50 disabled:text-muted"
                />
                <p class="text-xs text-secondary">
                  Maximum number of sessions that can run simultaneously.
                </p>
              </div>

              {/* Max Executors */}
              <div class="space-y-2">
                <div class="flex items-center justify-between">
                  <label class="block text-sm font-medium text-primary">Max Executors</label>
                  <label class="flex items-center space-x-2 text-sm text-secondary">
                    <input
                      type="checkbox"
                      checked={unlimitedExecutors()}
                      onChange={e => setUnlimitedExecutors(e.currentTarget.checked)}
                      class="rounded border-bdr text-brand focus:ring-brand"
                    />
                    <span>Unlimited</span>
                  </label>
                </div>
                <input
                  type="number"
                  value={maxExecutors()}
                  onInput={e => setMaxExecutors(e.currentTarget.value)}
                  disabled={unlimitedExecutors()}
                  min="0"
                  placeholder="e.g., 10"
                  class="block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 shadow-sm focus:border-brand focus:outline-none focus:ring-1 focus:ring-brand disabled:bg-surface-hover/50 disabled:text-muted"
                />
                <p class="text-xs text-secondary">Maximum number of executor instances.</p>
              </div>
            </div>
          </div>

          {/* Form Actions */}
          <div class="flex justify-end space-x-3">
            <button
              type="button"
              onClick={handleReset}
              class="rounded-md border border-bdr bg-surface-hover px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover focus:outline-none focus:ring-2 focus:ring-brand focus:ring-offset-2"
            >
              Reset
            </button>
            <button
              type="submit"
              disabled={saving()}
              class="inline-flex items-center rounded-md bg-brand px-4 py-2 text-sm font-medium text-black shadow-[0_0_15px_rgba(0,255,247,0.3)] hover:bg-brand-hover hover:shadow-[0_0_20px_rgba(0,255,247,0.4)] focus:outline-none focus:ring-2 focus:ring-brand focus:ring-offset-2 disabled:opacity-50"
            >
              <Show when={saving()}>
                <div class="mr-2 h-4 w-4 animate-spin rounded-full border-2 border-white border-t-transparent" />
              </Show>
              {saving() ? 'Saving...' : 'Save Quotas'}
            </button>
          </div>
        </form>
      </Show>
    </div>
  );
}
