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

import { createSignal, Show, onMount } from 'solid-js';
import { A } from '@solidjs/router';
import type { Tenant, TenantStatus } from '~/services/admin/types';
import { AdminApiError } from '~/services/admin/api';
import { TENANT_STATUS_CHIP, TENANT_STATUS_LABEL } from './TenantList';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { format, t, tn, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import { useAdminApi } from '~/services/admin/context';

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
 * Status actions configuration.
 */
const STATUS_ACTIONS: Record<TenantStatus, { label: Msg; nextStatus: TenantStatus }[]> = {
  active: [
    { label: t`Suspend`, nextStatus: 'suspended' },
    { label: t({ ctx: 'verb' })`Delete`, nextStatus: 'deleted' },
  ],
  suspended: [
    { label: t`Activate`, nextStatus: 'active' },
    { label: t({ ctx: 'verb' })`Delete`, nextStatus: 'deleted' },
  ],
  deleted: [{ label: t`Restore`, nextStatus: 'active' }],
};

export function TenantDetail(props: TenantDetailProps) {
  const api = useAdminApi();
  const [tenant, setTenant] = createSignal<Tenant | null>(props.initialData ?? null);
  const [loading, setLoading] = createSignal(!props.initialData);
  // A message, formatted when shown; the API's own error text is carried verbatim.
  const [error, setError] = createSignal<Msg | null>(null);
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
      const data = await api.getTenant(props.tenantId);
      setTenant(data);
    } catch (err) {
      console.error('Failed to fetch tenant:', err);
      if (err instanceof AdminApiError && err.status === 404) {
        setError(t`Tenant not found`);
      } else {
        setError(err instanceof Error ? verbatim(err.message) : t`Failed to load tenant`);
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

    const name = current.name;
    const confirmMessage =
      newStatus === 'deleted'
        ? t({
            comment: 'name is the tenant organization name.',
          })`Are you sure you want to delete "${name}"? This action cannot be undone.`
        : newStatus === 'suspended'
          ? t({
              comment: 'name is the tenant organization name.',
            })`Are you sure you want to suspend "${name}"?`
          : t({
              comment: 'name is the tenant organization name.',
            })`Are you sure you want to activate "${name}"?`;

    if (!window.confirm(format(confirmMessage))) {
      return;
    }

    setUpdating(true);

    try {
      if (newStatus === 'deleted') {
        await api.deleteTenant(current.id);
        // Refresh to show deleted status
        void fetchTenant();
      } else {
        const updated = await api.updateTenant(current.id, { status: newStatus });
        setTenant(updated);
      }
    } catch (err) {
      console.error('Failed to update tenant status:', err);
      setError(err instanceof Error ? verbatim(err.message) : t`Failed to update tenant`);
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
      setError(t`Name cannot be empty`);
      return;
    }

    if (newName === current.name) {
      setIsEditing(false);
      return;
    }

    setUpdating(true);

    try {
      const updated = await api.updateTenant(current.id, { name: newName });
      setTenant(updated);
      setIsEditing(false);
    } catch (err) {
      console.error('Failed to update tenant:', err);
      setError(err instanceof Error ? verbatim(err.message) : t`Failed to update tenant`);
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

  /** The metadata card's "Settings" value: how many settings the tenant overrides. */
  function settingsSummary(current: Tenant): string {
    const settings = current.settings;
    if (!settings) return format(t`Default settings`);
    const count = Object.keys(settings).length;
    return format(tn('{$count} custom setting', '{$count} custom settings', { count }));
  }

  return (
    <div class="space-y-6">
      {/* Breadcrumb */}
      <nav class="flex" aria-label={format(t`Breadcrumb`)}>
        <ol class="inline-flex items-center space-x-1 md:space-x-3">
          <li class="inline-flex items-center">
            <A
              href="/admin"
              class="inline-flex items-center text-sm font-medium text-secondary hover:text-primary"
            >
              {format(t`Admin`)}
            </A>
          </li>
          <li>
            <div class="flex items-center">
              <svg
                class="h-5 w-5 text-secondary rtl:-scale-x-100"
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
                class="ms-1 text-sm font-medium text-secondary hover:text-primary md:ms-2"
              >
                {format(t`Tenants`)}
              </A>
            </div>
          </li>
          <li aria-current="page">
            <div class="flex items-center">
              <svg
                class="h-5 w-5 text-secondary rtl:-scale-x-100"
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
              <span class="ms-1 text-sm font-medium text-primary md:ms-2">
                {tenant()?.name ?? format(t`Loading...`)}
              </span>
            </div>
          </li>
        </ol>
      </nav>

      {/* Error Message */}
      <Show when={error()}>
        {message => (
          <div
            class="rounded-lg border border-status-error/30 bg-status-error-bg p-4 text-sm text-status-error-text"
            role="alert"
          >
            {format(message())}
            <button
              onClick={() => setError(null)}
              class="ms-2 text-status-error-text underline hover:opacity-80"
            >
              {format(t`Dismiss`)}
            </button>
          </div>
        )}
      </Show>

      {/* Loading State */}
      <Show when={loading()}>
        <div class="flex items-center justify-center py-12">
          <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
          <span class="ms-2 text-secondary">{format(t`Loading tenant details...`)}</span>
        </div>
      </Show>

      {/* Tenant Details */}
      <Show when={!loading() && tenant()}>
        {currentTenant => (
          <div class="space-y-6">
            {/* Header Card */}
            <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-6`}>
              <div class="flex items-start justify-between">
                <div class="flex items-center space-x-4">
                  {/* Avatar */}
                  <div class="flex h-16 w-16 items-center justify-center rounded-full bg-brand/20 text-2xl font-bold text-brand">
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
                            class="input h-10 px-3 text-xl font-bold"
                            onKeyDown={e => {
                              if (e.key === 'Enter') void saveEdit();
                              if (e.key === 'Escape') cancelEdit();
                            }}
                          />
                          <button
                            onClick={() => void saveEdit()}
                            disabled={updating()}
                            class="btn btn-primary btn-sm"
                          >
                            {format(t({ ctx: 'verb' })`Save`)}
                          </button>
                          <button
                            onClick={cancelEdit}
                            class="rounded bg-surface-hover px-2 py-1 text-sm text-primary hover:bg-surface-hover"
                          >
                            {format(t`Cancel`)}
                          </button>
                        </div>
                      }
                    >
                      <div class="flex items-center space-x-2">
                        <h2 class="text-xl font-semibold text-heading">{currentTenant().name}</h2>
                        <button
                          onClick={startEditing}
                          class="rounded p-1 text-secondary hover:bg-surface-hover hover:text-primary"
                          aria-label={format(t`Edit name`)}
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

                    <div class="mt-1 flex items-center space-x-3 text-sm text-secondary">
                      <code class="rounded bg-surface-hover px-2 py-0.5">
                        {currentTenant().slug}
                      </code>
                      <span>|</span>
                      <span title={currentTenant().id} dir="ltr">
                        {currentTenant().id.slice(0, 8)}...
                      </span>
                    </div>
                  </div>
                </div>

                {/* Status Badge and Actions */}
                <div class="flex items-center space-x-4">
                  <span class={`chip ${TENANT_STATUS_CHIP[currentTenant().status]}`}>
                    {format(
                      TENANT_STATUS_LABEL[currentTenant().status] ??
                        verbatim(currentTenant().status),
                    )}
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
                      class="appearance-none cursor-pointer rounded-lg border border-bdr bg-surface-hover text-primary px-3 py-1.5 pe-8 text-sm focus:border-brand focus:outline-none focus-ring disabled:opacity-50"
                      aria-label={format(t`Change tenant status`)}
                    >
                      <option value="">{format(t`Change Status...`)}</option>
                      {STATUS_ACTIONS[currentTenant().status].map(action => (
                        <option value={action.nextStatus}>{format(action.label)}</option>
                      ))}
                    </select>
                    <svg
                      class="pointer-events-none absolute end-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                      fill="none"
                      stroke="currentColor"
                      viewBox="0 0 24 24"
                      aria-hidden="true"
                    >
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        stroke-width="2"
                        d="M19 9l-7 7-7-7"
                      />
                    </svg>
                  </div>
                </div>
              </div>

              {/* Metadata */}
              <div class="mt-6 grid grid-cols-1 gap-4 border-t border-bdr pt-6 sm:grid-cols-3">
                <div>
                  <dt class="text-sm font-medium text-secondary">{format(t`Created`)}</dt>
                  <dd class="mt-1 text-sm text-heading">
                    {formatDate(currentTenant().created_at)}
                  </dd>
                </div>
                <div>
                  <dt class="text-sm font-medium text-secondary">{format(t`Last Updated`)}</dt>
                  <dd class="mt-1 text-sm text-heading">
                    {formatDate(currentTenant().updated_at)}
                  </dd>
                </div>
                <div>
                  <dt class="text-sm font-medium text-secondary">{format(t`Settings`)}</dt>
                  <dd class="mt-1 text-sm text-heading">{settingsSummary(currentTenant())}</dd>
                </div>
              </div>
            </div>

            {/* Navigation Tabs */}
            <div class="border-b border-bdr">
              <nav class="-mb-px flex space-x-8" aria-label={format(t`Tabs`)}>
                <A
                  href={`/admin/tenants/${props.tenantId}`}
                  class="whitespace-nowrap border-b-2 border-brand px-1 py-4 text-sm font-medium text-brand"
                  end
                >
                  {format(t`Overview`)}
                </A>
                <A
                  href={`/admin/tenants/${props.tenantId}/quotas`}
                  class="whitespace-nowrap border-b-2 border-transparent px-1 py-4 text-sm font-medium text-secondary hover:border-bdr hover:text-primary"
                >
                  {format(t`Quotas`)}
                </A>
                <A
                  href={`/admin/tenants/${props.tenantId}/api-keys`}
                  class="whitespace-nowrap border-b-2 border-transparent px-1 py-4 text-sm font-medium text-secondary hover:border-bdr hover:text-primary"
                >
                  {format(t`API Keys`)}
                </A>
                <A
                  href={`/admin/tenants/${props.tenantId}/usage`}
                  class="whitespace-nowrap border-b-2 border-transparent px-1 py-4 text-sm font-medium text-secondary hover:border-bdr hover:text-primary"
                >
                  {format(t`Usage`)}
                </A>
              </nav>
            </div>

            {/* Quick Links */}
            <div class="grid grid-cols-1 gap-4 sm:grid-cols-3">
              <A
                href={`/admin/tenants/${props.tenantId}/quotas`}
                class={`group rounded-lg border ${SESSION_CARD_SURFACE} p-4 hover:border-brand/40 transition-all duration-base`}
              >
                <div class="flex items-center">
                  <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-brand/10 text-brand group-hover:bg-brand/20">
                    <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        stroke-width="2"
                        d="M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z"
                      />
                    </svg>
                  </div>
                  <div class="ms-4">
                    <h3 class="text-sm font-medium text-heading">{format(t`Manage Quotas`)}</h3>
                    <p class="text-sm text-secondary">{format(t`Configure resource limits`)}</p>
                  </div>
                </div>
              </A>

              <A
                href={`/admin/tenants/${props.tenantId}/api-keys`}
                class={`group rounded-lg border ${SESSION_CARD_SURFACE} p-4 hover:border-brand/40 transition-all duration-base`}
              >
                <div class="flex items-center">
                  <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-status-success-bg text-status-success-text group-hover:bg-status-success/25">
                    <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        stroke-width="2"
                        d="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z"
                      />
                    </svg>
                  </div>
                  <div class="ms-4">
                    <h3 class="text-sm font-medium text-heading">{format(t`API Keys`)}</h3>
                    <p class="text-sm text-secondary">{format(t`Manage authentication keys`)}</p>
                  </div>
                </div>
              </A>

              <A
                href={`/admin/tenants/${props.tenantId}/usage`}
                class={`group rounded-lg border ${SESSION_CARD_SURFACE} p-4 hover:border-brand/40 transition-all duration-base`}
              >
                <div class="flex items-center">
                  <div class="flex h-10 w-10 items-center justify-center rounded-lg bg-status-queued-bg text-status-queued-text group-hover:bg-status-queued/25">
                    <svg class="h-6 w-6" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        stroke-width="2"
                        d="M9 19v-6a2 2 0 00-2-2H5a2 2 0 00-2 2v6a2 2 0 002 2h2a2 2 0 002-2zm0 0V9a2 2 0 012-2h2a2 2 0 012 2v10m-6 0a2 2 0 002 2h2a2 2 0 002-2m0 0V5a2 2 0 012-2h2a2 2 0 012 2v14a2 2 0 01-2 2h-2a2 2 0 01-2-2z"
                      />
                    </svg>
                  </div>
                  <div class="ms-4">
                    <h3 class="text-sm font-medium text-heading">{format(t`Usage Analytics`)}</h3>
                    <p class="text-sm text-secondary">{format(t`View usage statistics`)}</p>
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
