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
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { format, t, tn, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import { useAdminApi } from '~/services/admin/context';

export interface TenantListProps {
  /** Initial tenants data (for SSR) */
  initialData?: TenantListResponse;
  /** Callback when a tenant is selected */
  onTenantSelect?: (tenant: Tenant) => void;
}

/**
 * Status badge colors for visual distinction.
 */
/** A tenant status's chip tone (TenantList and TenantDetail). */
export const TENANT_STATUS_CHIP: Record<TenantStatus, string> = {
  active: 'chip-success',
  suspended: 'chip-warning',
  deleted: 'chip-error',
};

/** A tenant status's chip text, as the status reads in a list (TenantList, TenantDetail, dashboard). */
export const TENANT_STATUS_LABEL: Record<TenantStatus, Msg> = {
  active: t({ comment: 'A tenant status chip.' })`active`,
  suspended: t({ comment: 'A tenant status chip.' })`suspended`,
  deleted: t({ comment: 'A tenant status chip.' })`deleted`,
};

export function TenantList(props: TenantListProps) {
  const api = useAdminApi();
  // State for tenant data
  const [tenants, setTenants] = createSignal<Tenant[]>(props.initialData?.tenants ?? []);
  const [total, setTotal] = createSignal(props.initialData?.total ?? 0);
  const [nextCursor, setNextCursor] = createSignal<string | undefined>(
    props.initialData?.next_cursor,
  );
  const [loading, setLoading] = createSignal(false);
  // A message, formatted when shown; the API's own error text is carried verbatim.
  const [error, setError] = createSignal<Msg | null>(null);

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
      const paginationQuery: Parameters<typeof api.listTenants>[0] = {
        limit: 20,
      };
      if (cursor !== undefined) {
        paginationQuery.cursor = cursor;
      }
      const response = await api.listTenants(paginationQuery);

      setTenants(response.tenants);
      setTotal(response.total);
      setNextCursor(response.next_cursor);
      setCurrentCursor(cursor);
    } catch (err) {
      console.error('Failed to fetch tenants:', err);
      setError(err instanceof Error ? verbatim(err.message) : t`Failed to load tenants`);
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

  /** "Showing 3 of 12 tenants": the filtered page against the server's total. */
  const showingSummary = () => {
    const count = total();
    const shown = filteredTenants().length;
    return format(
      tn('Showing {$shown} of {$count} tenant', 'Showing {$shown} of {$count} tenants', {
        count,
        shown,
      }),
    );
  };

  /** The pager's summary: this page's results against the server's total. */
  const pageSummary = () => {
    const count = filteredTenants().length;
    const all = total();
    return format(
      tn(
        'Showing page with {$count} result of {$all} total',
        'Showing page with {$count} results of {$all} total',
        { count, all },
      ),
    );
  };

  return (
    <div class="space-y-4">
      {/* Search and Filter Controls */}
      <div class="flex flex-col gap-4 sm:flex-row sm:items-center sm:justify-between">
        <div class="flex flex-1 gap-4">
          {/* Search Input */}
          <div class="relative flex-1 max-w-md">
            <input
              type="text"
              placeholder={format(t`Search tenants by name or slug...`)}
              value={searchQuery()}
              onInput={e => setSearchQuery(e.currentTarget.value)}
              class="input w-full ps-10 pe-4 text-sm"
              aria-label={format(t`Search tenants`)}
            />
            <svg
              class="absolute start-3 top-2.5 h-5 w-5 text-secondary"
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
              class="appearance-none cursor-pointer rounded-lg border border-bdr bg-surface-hover text-primary px-3 py-2 pe-8 text-sm focus:border-brand/50 focus-ring focus:outline-none"
              aria-label={format(t`Filter by status`)}
            >
              <option value="">{format(t`All Statuses`)}</option>
              <option value="active">{format(t`Active`)}</option>
              <option value="suspended">{format(t`Suspended`)}</option>
              <option value="deleted">{format(t`Deleted`)}</option>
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

        {/* Create Tenant Button */}
        <A href="/admin/tenants/new" class="btn btn-primary justify-center">
          <svg class="me-2 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M12 4v16m8-8H4"
            />
          </svg>
          {format(t`New Tenant`)}
        </A>
      </div>

      {/* Results Count */}
      <div class="text-sm text-secondary">{showingSummary()}</div>

      {/* Error Message */}
      <Show when={error()}>
        {message => (
          <div
            class="rounded-lg border border-status-error/30 bg-status-error-bg p-4 text-sm text-status-error-text"
            role="alert"
          >
            {format(message())}
          </div>
        )}
      </Show>

      {/* Loading State */}
      <Show when={loading()}>
        <div class="flex items-center justify-center py-8">
          <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
          <span class="ms-2 text-secondary">{format(t`Loading tenants...`)}</span>
        </div>
      </Show>

      {/* Tenant Table */}
      <Show when={!loading() && filteredTenants().length > 0}>
        <div class={`overflow-hidden rounded-lg border ${SESSION_CARD_SURFACE}`}>
          <table class="min-w-full divide-y divide-bdr-subtle">
            <thead class="bg-surface-hover">
              <tr>
                <th
                  scope="col"
                  class="px-6 py-3 text-start text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  {format(t`Tenant`)}
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-start text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  {format(t`Slug`)}
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-start text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  {format(t`Status`)}
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-start text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  {format(t`Created`)}
                </th>
                <th scope="col" class="relative px-6 py-3">
                  <span class="sr-only">{format(t`Actions`)}</span>
                </th>
              </tr>
            </thead>
            <tbody class="divide-y divide-bdr-subtle bg-surface-overlay">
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
                        <div class="ms-4">
                          <div class="text-sm font-medium text-heading">{tenant.name}</div>
                          <div class="text-sm text-secondary" dir="ltr">
                            {tenant.id.slice(0, 8)}...
                          </div>
                        </div>
                      </div>
                    </td>
                    <td class="whitespace-nowrap px-6 py-4">
                      <code class="rounded bg-surface-hover px-2 py-1 text-sm text-primary">
                        {tenant.slug}
                      </code>
                    </td>
                    <td class="whitespace-nowrap px-6 py-4">
                      <span class={`chip ${TENANT_STATUS_CHIP[tenant.status]}`}>
                        {format(TENANT_STATUS_LABEL[tenant.status] ?? verbatim(tenant.status))}
                      </span>
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-sm text-secondary">
                      {formatDate(tenant.created_at)}
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-end text-sm font-medium">
                      <A
                        href={`/admin/tenants/${tenant.id}`}
                        class="text-brand hover:text-brand"
                        onClick={e => e.stopPropagation()}
                      >
                        {format(t({ ctx: 'verb' })`View`)}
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
        <div class="rounded-lg border-2 border-dashed border-bdr/60 p-12 text-center">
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
          <h3 class="mt-2 text-sm font-medium text-heading">{format(t`No tenants found`)}</h3>
          <p class="mt-1 text-sm text-secondary">
            {searchQuery() || statusFilter()
              ? format(t`Try adjusting your search or filter criteria.`)
              : format(t`Get started by creating a new tenant.`)}
          </p>
          <Show when={!searchQuery() && !statusFilter()}>
            <div class="mt-6">
              <A href="/admin/tenants/new" class="btn btn-primary">
                <svg class="me-2 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M12 4v16m8-8H4"
                  />
                </svg>
                {format(t`New Tenant`)}
              </A>
            </div>
          </Show>
        </div>
      </Show>

      {/* Pagination Controls */}
      <Show when={!loading() && (currentCursor() || nextCursor())}>
        <div class="flex items-center justify-between border-t border-bdr bg-surface-overlay px-4 py-3 sm:px-6">
          <div class="flex flex-1 justify-between sm:hidden">
            <button
              onClick={loadFirstPage}
              disabled={!currentCursor()}
              class="relative inline-flex items-center rounded-lg border border-bdr bg-surface-overlay px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
            >
              {format(t`First`)}
            </button>
            <button
              onClick={loadNextPage}
              disabled={!nextCursor()}
              class="relative ms-3 inline-flex items-center rounded-md border border-bdr bg-surface-overlay px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
            >
              {format(t`Next`)}
            </button>
          </div>
          <div class="hidden sm:flex sm:flex-1 sm:items-center sm:justify-between">
            <div>
              <p class="text-sm text-primary">{pageSummary()}</p>
            </div>
            <div>
              <nav
                class="isolate inline-flex -space-x-px rounded-md shadow-sm"
                aria-label={format(t`Pagination`)}
              >
                <button
                  onClick={loadFirstPage}
                  disabled={!currentCursor()}
                  class="relative inline-flex items-center rounded-s-md px-3 py-2 text-sm font-semibold text-primary ring-1 ring-inset ring-bdr hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
                >
                  {format(t`First`)}
                </button>
                <button
                  onClick={loadNextPage}
                  disabled={!nextCursor()}
                  class="relative inline-flex items-center rounded-e-md px-3 py-2 text-sm font-semibold text-primary ring-1 ring-inset ring-bdr hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
                >
                  {format(t`Next`)}
                </button>
              </nav>
            </div>
          </div>
        </div>
      </Show>
    </div>
  );
}
