/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * TenantDetail Component
 *
 * Displays comprehensive tenant information with tabs for different sections:
 * - Overview: Basic tenant info and status
 * - Quotas: Resource limits configuration
 * - API Keys: Key management
 * - Usage: Statistics and analytics
 */

import { createSignal, createMemo, Show, onMount, JSX } from 'solid-js';
import { A } from '@solidjs/router';
import type { Tenant, TenantStatus } from '~/services/admin/types';
import { adminApiClient, AdminApiError } from '~/services/admin/api';

export interface TenantDetailProps {
  /** Tenant ID to display */
  tenantId: string;
  /** Initial tenant data (for SSR) */
  initialData?: Tenant;
  /** Active tab (controlled) */
  activeTab?: 'overview' | 'quotas' | 'api-keys' | 'usage';
  /** Callback when tab changes */
  onTabChange?: (tab: string) => void;
}

/**
 * Status badge colors for visual distinction.
 */
const STATUS_COLORS: Record<TenantStatus, string> = {
  active: 'bg-green-100 text-green-800 border-green-200',
  suspended: 'bg-yellow-100 text-yellow-800 border-yellow-200',
  deleted: 'bg-red-100 text-red-800 border-red-200',
};

/**
 * Status actions configuration.
 */
const STATUS_ACTIONS: Record<
  TenantStatus,
  { label: string; nextStatus: TenantStatus; color: string }[]
> = {
  active: [
    { label: 'Suspend', nextStatus: 'suspended', color: 'text-yellow-600 hover:text-yellow-700' },
    { label: 'Delete', nextStatus: 'deleted', color: 'text-red-600 hover:text-red-700' },
  ],
  suspended: [
    { label: 'Activate', nextStatus: 'active', color: 'text-green-600 hover:text-green-700' },
    { label: 'Delete', nextStatus: 'deleted', color: 'text-red-600 hover:text-red-700' },
  ],
  deleted: [
    { label: 'Restore', nextStatus: 'active', color: 'text-green-600 hover:text-green-700' },
  ],
};

export function TenantDetail(props: TenantDetailProps) {
  const [tenant, setTenant] = createSignal<Tenant | null>(props.initialData ?? null);
  const [loading, setLoading] = createSignal(!props.initialData);
  const [error, setError] = createSignal<string | null>(null);
  const [updating, setUpdating] = createSignal(false);

  // Editing state
  const [isEditing, setIsEditing] = createSignal(false);
  const [editName, setEditName] = createSignal('');

  /**
   * Fetch tenant details from the API.
   */
  async function fetchTenant() {
    setLoading(true);
    setError(null);

    try {
      const data = await adminApiClient.getTenant(props.tenantId);
      setTenant(data);
    } catch (err) {
      console.error('Failed to fetch tenant:', err);
      if (err instanceof AdminApiError && err.status === 404) {
        setError('Tenant not found');
      } else {
        setError(err instanceof Error ? err.message : 'Failed to load tenant');
      }
    } finally {
      setLoading(false);
    }
  }

  // Load tenant data on mount
  onMount(() => {
    if (!props.initialData) {
      void fetchTenant();
    }
  });

  /**
   * Update tenant status.
   */
  async function updateStatus(newStatus: TenantStatus) {
    const current = tenant();
    if (!current) return;

    const confirmMessage =
      newStatus === 'deleted'
        ? `Are you sure you want to delete "${current.name}"? This action cannot be undone.`
        : `Are you sure you want to ${newStatus === 'suspended' ? 'suspend' : 'activate'} "${current.name}"?`;

    if (!window.confirm(confirmMessage)) {
      return;
    }

    setUpdating(true);

    try {
      if (newStatus === 'deleted') {
        await adminApiClient.deleteTenant(current.id);
        // Refresh to show deleted status
        void fetchTenant();
      } else {
        const updated = await adminApiClient.updateTenant(current.id, { status: newStatus });
        setTenant(updated);
      }
    } catch (err) {
      console.error('Failed to update tenant status:', err);
      setError(err instanceof Error ? err.message : 'Failed to update tenant');
    } finally {
      setUpdating(false);
    }
  }

  /**
   * Start editing tenant name.
   */
  function startEditing() {
    const current = tenant();
    if (current) {
      setEditName(current.name);
      setIsEditing(true);
    }
  }

  /**
   * Save edited tenant name.
   */
  async function saveEdit() {
    const current = tenant();
    if (!current) return;

    const newName = editName().trim();
    if (!newName) {
      setError('Name cannot be empty');
      return;
    }

    if (newName === current.name) {
      setIsEditing(false);
      return;
    }

    setUpdating(true);

    try {
      const updated = await adminApiClient.updateTenant(current.id, { name: newName });
      setTenant(updated);
      setIsEditing(false);
    } catch (err) {
      console.error('Failed to update tenant:', err);
      setError(err instanceof Error ? err.message : 'Failed to update tenant');
    } finally {
      setUpdating(false);
    }
  }

  /**
   * Cancel editing.
   */
  function cancelEdit() {
    setIsEditing(false);
    setEditName('');
  }

  /**
   * Format date for display.
   */
  function formatDate(isoString: string): string {
    try {
      return new Date(isoString).toLocaleString('en-US', {
        year: 'numeric',
        month: 'long',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
      });
    } catch {
      return isoString;
    }
  }

  return (
    <div class="space-y-6">
      {/* Breadcrumb */}
      <nav class="flex" aria-label="Breadcrumb">
        <ol class="inline-flex items-center space-x-1 md:space-x-3">
          <li class="inline-flex items-center">
            <A
              href="/admin"
              class="inline-flex items-center text-sm font-medium text-gray-500 hover:text-gray-700"
            >
              Admin
            </A>
          </li>
          <li>
            <div class="flex items-center">
              <svg
                class="h-5 w-5 text-gray-400"
                fill="currentColor"
                viewBox="0 0 20 20"
                aria-hidden="true"
              >
                <path
                  fill-rule="evenodd"
                  d="M7.293 14.707a1 1 0 010-1.414L10.586 10 7.293 6.707a1 1 0 011.414-1.414l4 4a1 1 0 010 1.414l-4 4a1 1 0 01-1.414 0z"
                  clip-rule="evenodd"
                />
              </svg>
              <A
                href="/admin/tenants"
                class="ml-1 text-sm font-medium text-gray-500 hover:text-gray-700 md:ml-2"
              >
                Tenants
              </A>
            </div>
          </li>
          <li aria-current="page">
            <div class="flex items-center">
              <svg
                class="h-5 w-5 text-gray-400"
                fill="currentColor"
                viewBox="0 0 20 20"
                aria-hidden="true"
              >
                <path
                  fill-rule="evenodd"
                  d="M7.293 14.707a1 1 0 010-1.414L10.586 10 7.293 6.707a1 1 0 011.414-1.414l4 4a1 1 0 010 1.414l-4 4a1 1 0 01-1.414 0z"
                  clip-rule="evenodd"
                />
              </svg>
              <span class="ml-1 text-sm font-medium text-gray-700 md:ml-2">
                {tenant()?.name ?? 'Loading...'}
              </span>
            </div>
          </li>
        </ol>
      </nav>

      {/* Error Message */}
      <Show when={error()}>
        <div
          class="rounded-lg border border-red-200 bg-red-50 p-4 text-sm text-red-700"
          role="alert"
        >
          {error()}
          <button
            onClick={() => setError(null)}
            class="ml-2 text-red-600 underline hover:text-red-700"
          >
            Dismiss
          </button>
        </div>
      </Show>

      {/* Loading State */}
      <Show when={loading()}>
        <div class="flex items-center justify-center py-12">
          <div class="h-8 w-8 animate-spin rounded-full border-4 border-blue-600 border-t-transparent" />
          <span class="ml-2 text-gray-600">Loading tenant details...</span>
        </div>
      </Show>

      {/* Tenant Details */}
      <Show when={!loading() && tenant()}>
        {currentTenant => (
          <div class="space-y-6">
            {/* Header Card */}
            <div class="rounded-lg border border-gray-200 bg-white p-6 shadow-sm">
              <div class="flex items-start justify-between">
                <div class="flex items-center space-x-4">
                  {/* Avatar */}
                  <div class="flex h-16 w-16 items-center justify-center rounded-full bg-blue-100 text-2xl font-bold text-blue-600">
                    {currentTenant().name.charAt(0).toUpperCase()}
                  </div>

                  {/* Name and Info */}
                  <div>
                    <Show
                      when={!isEditing()}
                      fallback={
                        <div class="flex items-center space-x-2">
                          <input
                            type="text"
                            value={editName()}
                            onInput={e => setEditName(e.currentTarget.value)}
                            class="rounded-md border border-gray-300 px-3 py-1 text-xl font-bold focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
                            onKeyDown={e => {
                              if (e.key === 'Enter') void saveEdit();
                              if (e.key === 'Escape') cancelEdit();
                            }}
                          />
                          <button
                            onClick={() => void saveEdit()}
                            disabled={updating()}
                            class="rounded bg-blue-600 px-2 py-1 text-sm text-white hover:bg-blue-700 disabled:opacity-50"
                          >
                            Save
                          </button>
                          <button
                            onClick={cancelEdit}
                            class="rounded bg-gray-200 px-2 py-1 text-sm text-gray-700 hover:bg-gray-300"
                          >
                            Cancel
                          </button>
                        </div>
                      }
                    >
                      <div class="flex items-center space-x-2">
                        <h1 class="text-2xl font-bold text-gray-900">{currentTenant().name}</h1>
                        <button
                          onClick={startEditing}
                          class="rounded p-1 text-gray-400 hover:bg-gray-100 hover:text-gray-600"
                          aria-label="Edit name"
                        >
                          <svg
                            class="h-4 w-4"
                            fill="none"
                            stroke="currentColor"
                            viewBox="0 0 24 24"
                          >
                            <path
                              stroke-linecap="round"
                              stroke-linejoin="round"
                              stroke-width="2"
                              d="M15.232 5.232l3.536 3.536m-2.036-5.036a2.5 2.5 0 113.536 3.536L6.5 21.036H3v-3.572L16.732 3.732z"
                            />
                          </svg>
                        </button>
                      </div>
                    </Show>

                    <div class="mt-1 flex items-center space-x-3 text-sm text-gray-500">
                      <code class="rounded bg-gray-100 px-2 py-0.5">{currentTenant().slug}</code>
                      <span>|</span>
                      <span title={currentTenant().id}>{currentTenant().id.slice(0, 8)}...</span>
                    </div>
                  </div>
                </div>

                {/* Status Badge and Actions */}
                <div class="flex items-center space-x-4">
                  <span
                    class={`inline-flex rounded-full border px-3 py-1 text-sm font-semibold ${STATUS_COLORS[currentTenant().status]}`}
                  >
                    {currentTenant().status}
                  </span>

                  {/* Status Actions Dropdown */}
                  <div class="relative">
                    <select
                      disabled={updating()}
                      onChange={e => {
                        const newStatus = e.currentTarget.value as TenantStatus;
                        if (newStatus) {
                          void updateStatus(newStatus);
                          e.currentTarget.value = '';
                        }
                      }}
                      class="rounded-md border border-gray-300 bg-white px-3 py-1.5 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500 disabled:opacity-50"
                      aria-label="Change tenant status"
                    >
                      <option value="">Change Status...</option>
                      {STATUS_ACTIONS[currentTenant().status].map(action => (
                        <option value={action.nextStatus}>{action.label}</option>
                      ))}
                    </select>
                  </div>
                </div>
              </div>

              {/* Metadata */}
              <div class="mt-6 grid grid-cols-1 gap-4 border-t border-gray-200 pt-6 sm:grid-cols-3">
                <div>
                  <dt class="text-sm font-medium text-gray-500">Created</dt>
                  <dd class="mt-1 text-sm text-gray-900">
                    {formatDate(currentTenant().created_at)}
                  </dd>
                </div>
                <div>
                  <dt class="text-sm font-medium text-gray-500">Last Updated</dt>
                  <dd class="mt-1 text-sm text-gray-900">
                    {formatDate(currentTenant().updated_at)}
                  </dd>
                </div>
                <div>
                  <dt class="text-sm font-medium text-gray-500">Settings</dt>
                  <dd class="mt-1 text-sm text-gray-900">
                    {currentTenant().settings
                      ? `${Object.keys(currentTenant().settings!).length} custom settings`
                      : 'Default settings'}
                  </dd>
                </div>
              </div>
            </div>

            {/* Navigation Tabs */}
            <div class="border-b border-gray-200">
              <nav class="-mb-px flex space-x-8" aria-label="Tabs">
                <A
                  href={`/admin/tenants/${props.tenantId}`}
                  class="whitespace-nowrap border-b-2 border-blue-500 px-1 py-4 text-sm font-medium text-blue-600"
                  end
                >
                  Overview
                </A>
                <A
                  href={`/admin/tenants/${props.tenantId}/quotas`}
                  class="whitespace-nowrap border-b-2 border-transparent px-1 py-4 text-sm font-medium text-gray-500 hover:border-gray-300 hover:text-gray-700"
                >
                  Quotas
                </A>
                <A
                  href={`/admin/tenants/${props.tenantId}/api-keys`}
                  class="whitespace-nowrap border-b-2 border-transparent px-1 py-4 text-sm font-medium text-gray-500 hover:border-gray-300 hover:text-gray-700"
                >
                  API Keys
                </A>
                <A
                  href={`/admin/tenants/${props.tenantId}/usage`}
                  class="whitespace-nowrap border-b-2 border-transparent px-1 py-4 text-sm font-medium text-gray-500 hover:border-gray-300 hover:text-gray-700"
                >
                  Usage
                </A>
              </nav>
            </div>

            {/* Quick Links */}
            <div class="grid grid-cols-1 gap-4 sm:grid-cols-3">
              <A
                href={`/admin/tenants/${props.tenantId}/quotas`}
                class="group rounded-lg border border-gray-200 bg-white p-4 shadow-sm hover:border-blue-500 hover:shadow-md"
              >
                <div class="flex items-center">
                  <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-blue-50 text-blue-600 group-hover:bg-blue-100">
                    <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        stroke-width="2"
                        d="M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z"
                      />
                    </svg>
                  </div>
                  <div class="ml-4">
                    <h3 class="text-sm font-medium text-gray-900">Manage Quotas</h3>
                    <p class="text-sm text-gray-500">Configure resource limits</p>
                  </div>
                </div>
              </A>

              <A
                href={`/admin/tenants/${props.tenantId}/api-keys`}
                class="group rounded-lg border border-gray-200 bg-white p-4 shadow-sm hover:border-blue-500 hover:shadow-md"
              >
                <div class="flex items-center">
                  <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-green-50 text-green-600 group-hover:bg-green-100">
                    <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        stroke-width="2"
                        d="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z"
                      />
                    </svg>
                  </div>
                  <div class="ml-4">
                    <h3 class="text-sm font-medium text-gray-900">API Keys</h3>
                    <p class="text-sm text-gray-500">Manage authentication keys</p>
                  </div>
                </div>
              </A>

              <A
                href={`/admin/tenants/${props.tenantId}/usage`}
                class="group rounded-lg border border-gray-200 bg-white p-4 shadow-sm hover:border-blue-500 hover:shadow-md"
              >
                <div class="flex items-center">
                  <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-purple-50 text-purple-600 group-hover:bg-purple-100">
                    <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        stroke-width="2"
                        d="M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z"
                      />
                    </svg>
                  </div>
                  <div class="ml-4">
                    <h3 class="text-sm font-medium text-gray-900">Usage Analytics</h3>
                    <p class="text-sm text-gray-500">View usage statistics</p>
                  </div>
                </div>
              </A>
            </div>
          </div>
        )}
      </Show>
    </div>
  );
}
