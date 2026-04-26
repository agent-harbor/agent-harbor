/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * TenantList Component
 *
 * Displays a paginated, searchable, and filterable list of tenants.
 * Supports status filtering and cursor-based pagination.
 */

import { createSignal, createMemo, For, Show, onMount } from 'solid-js';
import { A } from '@solidjs/router';
import type { Tenant, TenantStatus, TenantListResponse } from '~/services/admin/types';
import { adminApiClient } from '~/services/admin/api';

export interface TenantListProps {
  /** Initial tenants data (for SSR) */
  initialData?: TenantListResponse;
  /** Callback when a tenant is selected */
  onTenantSelect?: (tenant: Tenant) => void;
}

/**
 * Status badge colors for visual distinction.
 */
const STATUS_COLORS: Record<TenantStatus, string> = {
  active: 'bg-green-900/30 text-green-400',
  suspended: 'bg-yellow-900/30 text-yellow-400',
  deleted: 'bg-red-900/30 text-red-400',
};

export function TenantList(props: TenantListProps) {
  // State for tenant data
  const [tenants, setTenants] = createSignal<Tenant[]>(props.initialData?.tenants ?? []);
  const [total, setTotal] = createSignal(props.initialData?.total ?? 0);
  const [nextCursor, setNextCursor] = createSignal<string | undefined>(
    props.initialData?.next_cursor,
  );
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  // Filter state
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal<TenantStatus | ''>('');

  // Pagination state - track the current cursor for the displayed page
  const [currentCursor, setCurrentCursor] = createSignal<string | undefined>(undefined);

  /**
   * Fetch tenants from the API with current filters.
   */
  async function fetchTenants(cursor?: string) {
    setLoading(true);
    setError(null);

    try {
      // Build pagination query conditionally to satisfy exactOptionalPropertyTypes
      const paginationQuery: Parameters<typeof adminApiClient.listTenants>[0] = {
        limit: 20,
      };
      if (cursor !== undefined) {
        paginationQuery.cursor = cursor;
      }
      const response = await adminApiClient.listTenants(paginationQuery);

      setTenants(response.tenants);
      setTotal(response.total);
      setNextCursor(response.next_cursor);
      setCurrentCursor(cursor);
    } catch (err) {
      console.error('Failed to fetch tenants:', err);
      setError(err instanceof Error ? err.message : 'Failed to load tenants');
    } finally {
      setLoading(false);
    }
  }

  // Load initial data on mount (client-side)
  onMount(() => {
    if (!props.initialData) {
      void fetchTenants();
    }
  });

  /**
   * Filtered tenants based on search query and status filter.
   * Note: Server-side filtering would be more efficient for large datasets.
   */
  const filteredTenants = createMemo(() => {
    let result = tenants();

    // Filter by search query (name or slug)
    const query = searchQuery().toLowerCase().trim();
    if (query) {
      result = result.filter(
        tenant =>
          tenant.name.toLowerCase().includes(query) || tenant.slug.toLowerCase().includes(query),
      );
    }

    // Filter by status
    const status = statusFilter();
    if (status) {
      result = result.filter(tenant => tenant.status === status);
    }

    return result;
  });

  /**
   * Handle pagination - load next page.
   */
  function loadNextPage() {
    const cursor = nextCursor();
    if (cursor) {
      void fetchTenants(cursor);
    }
  }

  /**
   * Handle pagination - go back to first page.
   */
  function loadFirstPage() {
    void fetchTenants(undefined);
  }

  /**
   * Format date for display.
   */
  function formatDate(isoString: string): string {
    try {
      return new Date(isoString).toLocaleDateString('en-US', {
        year: 'numeric',
        month: 'short',
        day: 'numeric',
      });
    } catch {
      return isoString;
    }
  }

  return (
    <div class="space-y-4">
      {/* Search and Filter Controls */}
      <div class="flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
        <div class="flex flex-1 gap-4">
          {/* Search Input */}
          <div class="relative flex-1 max-w-md">
            <input
              type="text"
              placeholder="Search tenants by name or slug..."
              value={searchQuery()}
              onInput={e => setSearchQuery(e.currentTarget.value)}
              class="w-full rounded-lg border border-default bg-surface-hover text-primary placeholder-muted py-2 pl-10 pr-4 text-sm focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
              aria-label="Search tenants"
            />
            <svg
              class="absolute left-3 top-2.5 h-5 w-5 text-secondary"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
              />
            </svg>
          </div>

          {/* Status Filter */}
          <div class="relative">
            <select
              value={statusFilter()}
              onChange={e => setStatusFilter(e.currentTarget.value as TenantStatus | '')}
              class="appearance-none cursor-pointer rounded-lg border border-default bg-surface-hover text-primary px-3 py-2 pr-8 text-sm focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
              aria-label="Filter by status"
            >
              <option value="">All Statuses</option>
              <option value="active">Active</option>
              <option value="suspended">Suspended</option>
              <option value="deleted">Deleted</option>
            </select>
            <svg
              class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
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

        {/* Create Tenant Button */}
        <A
          href="/admin/tenants/new"
          class="inline-flex items-center justify-center rounded-lg bg-brand px-4 py-2 text-sm font-medium text-black shadow-[0_0_15px_rgba(0,255,247,0.3)] hover:bg-brand-hover hover:shadow-[0_0_20px_rgba(0,255,247,0.4)] focus:outline-none focus:ring-2 focus:ring-brand focus:ring-offset-2"
        >
          <svg class="mr-2 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M12 4v16m8-8H4"
            />
          </svg>
          New Tenant
        </A>
      </div>

      {/* Results Count */}
      <div class="text-sm text-secondary">
        Showing {filteredTenants().length} of {total()} tenants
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

      {/* Loading State */}
      <Show when={loading()}>
        <div class="flex items-center justify-center py-8">
          <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
          <span class="ml-2 text-secondary">Loading tenants...</span>
        </div>
      </Show>

      {/* Tenant Table */}
      <Show when={!loading() && filteredTenants().length > 0}>
        <div class="overflow-hidden rounded-lg border border-subtle bg-surface-overlay shadow-sm">
          <table class="min-w-full divide-y divide-border-subtle">
            <thead class="bg-surface-hover">
              <tr>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  Tenant
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  Slug
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  Status
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  Created
                </th>
                <th scope="col" class="relative px-6 py-3">
                  <span class="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody class="divide-y divide-border-subtle bg-surface-overlay">
              <For each={filteredTenants()}>
                {tenant => (
                  <tr
                    class="hover:bg-surface-hover/50 cursor-pointer"
                    onClick={() => props.onTenantSelect?.(tenant)}
                    data-testid="tenant-row"
                  >
                    <td class="whitespace-nowrap px-6 py-4">
                      <div class="flex items-center">
                        <div class="flex h-10 w-10 items-center justify-center rounded-full bg-surface-hover text-secondary">
                          {tenant.name.charAt(0).toUpperCase()}
                        </div>
                        <div class="ml-4">
                          <div class="text-sm font-medium text-heading">{tenant.name}</div>
                          <div class="text-sm text-secondary">{tenant.id.slice(0, 8)}...</div>
                        </div>
                      </div>
                    </td>
                    <td class="whitespace-nowrap px-6 py-4">
                      <code class="rounded bg-surface-hover px-2 py-1 text-sm text-primary">
                        {tenant.slug}
                      </code>
                    </td>
                    <td class="whitespace-nowrap px-6 py-4">
                      <span
                        class={`inline-flex rounded-full px-2 py-1 text-xs font-semibold ${STATUS_COLORS[tenant.status]}`}
                      >
                        {tenant.status}
                      </span>
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-sm text-secondary">
                      {formatDate(tenant.created_at)}
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-right text-sm font-medium">
                      <A
                        href={`/admin/tenants/${tenant.id}`}
                        class="text-brand hover:text-brand"
                        onClick={e => e.stopPropagation()}
                      >
                        View
                      </A>
                    </td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </div>
      </Show>

      {/* Empty State */}
      <Show when={!loading() && filteredTenants().length === 0}>
        <div class="rounded-lg border-2 border-dashed border-default/60 p-12 text-center">
          <svg
            class="mx-auto h-12 w-12 text-secondary"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M19 21V5a2 2 0 00-2-2H7a2 2 0 00-2 2v16m14 0h2m-2 0h-5m-9 0H3m2 0h5M9 7h1m-1 4h1m4-4h1m-1 4h1m-5 10v-5a1 1 0 011-1h2a1 1 0 011 1v5m-4 0h4"
            />
          </svg>
          <h3 class="mt-2 text-sm font-medium text-heading">No tenants found</h3>
          <p class="mt-1 text-sm text-secondary">
            {searchQuery() || statusFilter()
              ? 'Try adjusting your search or filter criteria.'
              : 'Get started by creating a new tenant.'}
          </p>
          <Show when={!searchQuery() && !statusFilter()}>
            <div class="mt-6">
              <A
                href="/admin/tenants/new"
                class="inline-flex items-center rounded-xl bg-brand px-4 py-2 text-sm font-medium text-black shadow-[0_0_15px_rgba(0,255,247,0.3)] hover:bg-brand-hover hover:shadow-[0_0_20px_rgba(0,255,247,0.4)]"
              >
                <svg class="mr-2 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M12 4v16m8-8H4"
                  />
                </svg>
                New Tenant
              </A>
            </div>
          </Show>
        </div>
      </Show>

      {/* Pagination Controls */}
      <Show when={!loading() && (currentCursor() || nextCursor())}>
        <div class="flex items-center justify-between border-t border-default bg-surface-overlay px-4 py-3 sm:px-6">
          <div class="flex flex-1 justify-between sm:hidden">
            <button
              onClick={loadFirstPage}
              disabled={!currentCursor()}
              class="relative inline-flex items-center rounded-lg border border-default bg-surface-overlay px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
            >
              First
            </button>
            <button
              onClick={loadNextPage}
              disabled={!nextCursor()}
              class="relative ml-3 inline-flex items-center rounded-md border border-default bg-surface-overlay px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
            >
              Next
            </button>
          </div>
          <div class="hidden sm:flex sm:flex-1 sm:items-center sm:justify-between">
            <div>
              <p class="text-sm text-primary">
                Showing page with <span class="font-medium">{filteredTenants().length}</span>{' '}
                results of <span class="font-medium">{total()}</span> total
              </p>
            </div>
            <div>
              <nav
                class="isolate inline-flex -space-x-px rounded-md shadow-sm"
                aria-label="Pagination"
              >
                <button
                  onClick={loadFirstPage}
                  disabled={!currentCursor()}
                  class="relative inline-flex items-center rounded-l-md px-3 py-2 text-sm font-semibold text-primary ring-1 ring-inset ring-border-default hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
                >
                  First
                </button>
                <button
                  onClick={loadNextPage}
                  disabled={!nextCursor()}
                  class="relative inline-flex items-center rounded-r-md px-3 py-2 text-sm font-semibold text-primary ring-1 ring-inset ring-border-default hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
                >
                  Next
                </button>
              </nav>
            </div>
          </div>
        </div>
      </Show>
    </div>
  );
}
