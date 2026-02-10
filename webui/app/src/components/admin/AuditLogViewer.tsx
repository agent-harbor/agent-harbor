/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * AuditLogViewer Component
 *
 * Displays a filterable, paginated audit log table with export capability.
 * Supports filtering by tenant, session, event type, path, and time range.
 */

import { createSignal, Show, For, onMount, createMemo } from 'solid-js';
import type { AuditLogEntry, AuditLogQuery, AuditLogResponse } from '~/services/admin/types';
import { adminApiClient, AdminApiError } from '~/services/admin/api';

export interface AuditLogViewerProps {
  /** Optional tenant ID to pre-filter */
  tenantId?: string;
  /** Initial audit log data (for SSR) */
  initialData?: AuditLogResponse;
}

/**
 * Event type badge colors.
 */
const EVENT_TYPE_COLORS: Record<string, string> = {
  fs_access_decision: 'bg-blue-100 text-blue-800',
  api_call: 'bg-green-100 text-green-800',
  login: 'bg-purple-100 text-purple-800',
  logout: 'bg-gray-100 text-gray-800',
  permission_change: 'bg-yellow-100 text-yellow-800',
  default: 'bg-gray-100 text-gray-800',
};

export function AuditLogViewer(props: AuditLogViewerProps) {
  const [entries, setEntries] = createSignal<AuditLogEntry[]>(props.initialData?.entries ?? []);
  const [total, setTotal] = createSignal(props.initialData?.total ?? 0);
  const [loading, setLoading] = createSignal(!props.initialData);
  const [error, setError] = createSignal<string | null>(null);
  const [exporting, setExporting] = createSignal(false);

  // Filter state
  const [tenantFilter, setTenantFilter] = createSignal(props.tenantId ?? '');
  const [sessionFilter, setSessionFilter] = createSignal('');
  const [eventTypeFilter, setEventTypeFilter] = createSignal('');
  const [pathFilter, setPathFilter] = createSignal('');
  const [deniedOnly, setDeniedOnly] = createSignal(false);
  const [startDate, setStartDate] = createSignal('');
  const [endDate, setEndDate] = createSignal('');

  // Pagination state
  const [offset, setOffset] = createSignal(0);
  const [limit] = createSignal(50);

  // Expanded entry for details view
  const [expandedEntry, setExpandedEntry] = createSignal<number | null>(null);

  /**
   * Build query from current filter state.
   */
  function buildQuery(): AuditLogQuery {
    const query: AuditLogQuery = {
      limit: limit(),
      offset: offset(),
    };

    if (tenantFilter()) query.tenant_id = tenantFilter();
    if (sessionFilter()) query.session_id = sessionFilter();
    if (eventTypeFilter()) query.event_type = eventTypeFilter();
    if (pathFilter()) query.path = pathFilter();
    if (deniedOnly()) query.denied_only = true;

    if (startDate()) {
      query.start_time = Math.floor(new Date(startDate()).getTime() / 1000);
    }
    if (endDate()) {
      query.end_time = Math.floor(new Date(endDate()).getTime() / 1000);
    }

    return query;
  }

  /**
   * Fetch audit logs from the API.
   */
  async function fetchLogs() {
    setLoading(true);
    setError(null);

    try {
      const response = await adminApiClient.queryAuditLogs(buildQuery());
      setEntries(response.entries);
      setTotal(response.total);
    } catch (err) {
      console.error('Failed to fetch audit logs:', err);
      if (err instanceof AdminApiError) {
        setError(err.message);
      } else {
        setError(err instanceof Error ? err.message : 'Failed to load audit logs');
      }
    } finally {
      setLoading(false);
    }
  }

  // Load logs on mount
  onMount(() => {
    if (!props.initialData) {
      void fetchLogs();
    }
  });

  /**
   * Apply filters and reset pagination.
   */
  function applyFilters() {
    setOffset(0);
    void fetchLogs();
  }

  /**
   * Clear all filters.
   */
  function clearFilters() {
    setTenantFilter(props.tenantId ?? '');
    setSessionFilter('');
    setEventTypeFilter('');
    setPathFilter('');
    setDeniedOnly(false);
    setStartDate('');
    setEndDate('');
    setOffset(0);
    void fetchLogs();
  }

  /**
   * Navigate to next page.
   */
  function nextPage() {
    const newOffset = offset() + limit();
    if (newOffset < total()) {
      setOffset(newOffset);
      void fetchLogs();
    }
  }

  /**
   * Navigate to previous page.
   */
  function prevPage() {
    const newOffset = Math.max(0, offset() - limit());
    setOffset(newOffset);
    void fetchLogs();
  }

  /**
   * Format Unix timestamp to human-readable date.
   */
  function formatTimestamp(unixSeconds: number): string {
    try {
      return new Date(unixSeconds * 1000).toLocaleString('en-US', {
        year: 'numeric',
        month: 'short',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
        second: '2-digit',
      });
    } catch {
      return String(unixSeconds);
    }
  }

  /**
   * Get color for event type badge.
   */
  function getEventTypeColor(eventType: string): string {
    const color = EVENT_TYPE_COLORS[eventType];
    // Access 'default' using bracket notation since it comes from index signature
    const defaultColor = EVENT_TYPE_COLORS['default'];
    // Both color and defaultColor could be undefined due to index signature, but we know 'default' exists
    return color ?? defaultColor ?? 'bg-gray-100 text-gray-800';
  }

  /**
   * Export logs to CSV.
   */
  async function exportToCsv() {
    setExporting(true);
    setError(null);

    try {
      // Fetch all logs matching current filters (up to 1000)
      const query = buildQuery();
      query.limit = 1000;
      query.offset = 0;

      const response = await adminApiClient.queryAuditLogs(query);

      // Build CSV content
      const headers = [
        'ID',
        'Timestamp',
        'Tenant ID',
        'Session ID',
        'Event Type',
        'Path',
        'Operation',
        'PID',
        'Allowed',
        'Reason',
        'Created At',
      ];

      const rows = response.entries.map(entry => [
        entry.id,
        formatTimestamp(entry.timestamp),
        entry.tenant_id,
        entry.session_id ?? '',
        entry.event_type,
        entry.path,
        entry.operation,
        entry.pid,
        entry.allowed ? 'Yes' : 'No',
        entry.reason ?? '',
        entry.created_at,
      ]);

      const csvContent = [
        headers.join(','),
        ...rows.map(row => row.map(cell => `"${String(cell).replace(/"/g, '""')}"`).join(',')),
      ].join('\n');

      // Create and download file
      const blob = new Blob([csvContent], { type: 'text/csv;charset=utf-8;' });
      const url = URL.createObjectURL(blob);
      const link = document.createElement('a');
      link.href = url;
      link.download = `audit-logs-${new Date().toISOString().slice(0, 10)}.csv`;
      document.body.appendChild(link);
      link.click();
      document.body.removeChild(link);
      URL.revokeObjectURL(url);
    } catch (err) {
      console.error('Failed to export audit logs:', err);
      setError(err instanceof Error ? err.message : 'Failed to export audit logs');
    } finally {
      setExporting(false);
    }
  }

  /**
   * Toggle entry expansion for details view.
   */
  function toggleExpand(id: number) {
    setExpandedEntry(prev => (prev === id ? null : id));
  }

  // Calculate pagination info
  const currentPage = createMemo(() => Math.floor(offset() / limit()) + 1);
  const totalPages = createMemo(() => Math.ceil(total() / limit()));
  const showingFrom = createMemo(() => offset() + 1);
  const showingTo = createMemo(() => Math.min(offset() + limit(), total()));

  return (
    <div class="space-y-6">
      {/* Header */}
      <div class="flex items-center justify-between">
        <div>
          <h2 class="text-lg font-medium text-gray-900">Audit Logs</h2>
          <p class="mt-1 text-sm text-gray-500">
            View and filter security and access events across tenants.
          </p>
        </div>
        <button
          onClick={() => void exportToCsv()}
          disabled={exporting() || entries().length === 0}
          class="inline-flex items-center rounded-md border border-gray-300 bg-white px-4 py-2 text-sm font-medium text-gray-700 hover:bg-gray-50 disabled:opacity-50"
        >
          <Show
            when={!exporting()}
            fallback={
              <div class="mr-2 h-4 w-4 animate-spin rounded-full border-2 border-gray-600 border-t-transparent" />
            }
          >
            <svg class="mr-2 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M4 16v1a3 3 0 003 3h10a3 3 0 003-3v-1m-4-4l-4 4m0 0l-4-4m4 4V4"
              />
            </svg>
          </Show>
          {exporting() ? 'Exporting...' : 'Export CSV'}
        </button>
      </div>

      {/* Filters */}
      <div class="rounded-lg border border-gray-200 bg-white p-4 shadow-sm">
        <div class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4">
          {/* Tenant Filter */}
          <Show when={!props.tenantId}>
            <div>
              <label class="block text-xs font-medium text-gray-700">Tenant ID</label>
              <input
                type="text"
                value={tenantFilter()}
                onInput={e => setTenantFilter(e.currentTarget.value)}
                placeholder="Filter by tenant..."
                class="mt-1 block w-full rounded-md border border-gray-300 px-3 py-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
              />
            </div>
          </Show>

          {/* Session Filter */}
          <div>
            <label class="block text-xs font-medium text-gray-700">Session ID</label>
            <input
              type="text"
              value={sessionFilter()}
              onInput={e => setSessionFilter(e.currentTarget.value)}
              placeholder="Filter by session..."
              class="mt-1 block w-full rounded-md border border-gray-300 px-3 py-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
            />
          </div>

          {/* Event Type Filter */}
          <div>
            <label class="block text-xs font-medium text-gray-700">Event Type</label>
            <select
              value={eventTypeFilter()}
              onChange={e => setEventTypeFilter(e.currentTarget.value)}
              class="mt-1 block w-full rounded-md border border-gray-300 px-3 py-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
            >
              <option value="">All Types</option>
              <option value="fs_access_decision">FS Access Decision</option>
              <option value="api_call">API Call</option>
              <option value="login">Login</option>
              <option value="logout">Logout</option>
              <option value="permission_change">Permission Change</option>
            </select>
          </div>

          {/* Path Filter */}
          <div>
            <label class="block text-xs font-medium text-gray-700">Path (contains)</label>
            <input
              type="text"
              value={pathFilter()}
              onInput={e => setPathFilter(e.currentTarget.value)}
              placeholder="Filter by path..."
              class="mt-1 block w-full rounded-md border border-gray-300 px-3 py-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
            />
          </div>

          {/* Start Date */}
          <div>
            <label class="block text-xs font-medium text-gray-700">Start Date</label>
            <input
              type="datetime-local"
              value={startDate()}
              onInput={e => setStartDate(e.currentTarget.value)}
              class="mt-1 block w-full rounded-md border border-gray-300 px-3 py-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
            />
          </div>

          {/* End Date */}
          <div>
            <label class="block text-xs font-medium text-gray-700">End Date</label>
            <input
              type="datetime-local"
              value={endDate()}
              onInput={e => setEndDate(e.currentTarget.value)}
              class="mt-1 block w-full rounded-md border border-gray-300 px-3 py-2 text-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
            />
          </div>

          {/* Denied Only */}
          <div class="flex items-end">
            <label class="flex items-center space-x-2">
              <input
                type="checkbox"
                checked={deniedOnly()}
                onChange={e => setDeniedOnly(e.currentTarget.checked)}
                class="rounded border-gray-300 text-blue-600 focus:ring-blue-500"
              />
              <span class="text-sm text-gray-700">Denied only</span>
            </label>
          </div>

          {/* Filter Actions */}
          <div class="flex items-end space-x-2">
            <button
              onClick={applyFilters}
              class="rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-700"
            >
              Apply
            </button>
            <button
              onClick={clearFilters}
              class="rounded-md border border-gray-300 bg-white px-4 py-2 text-sm font-medium text-gray-700 hover:bg-gray-50"
            >
              Clear
            </button>
          </div>
        </div>
      </div>

      {/* Error Message */}
      <Show when={error()}>
        <div
          class="rounded-lg border border-red-200 bg-red-50 p-4 text-sm text-red-700"
          role="alert"
        >
          {error()}
        </div>
      </Show>

      {/* Loading State */}
      <Show when={loading()}>
        <div class="flex items-center justify-center py-12">
          <div class="h-8 w-8 animate-spin rounded-full border-4 border-blue-600 border-t-transparent" />
          <span class="ml-2 text-gray-600">Loading audit logs...</span>
        </div>
      </Show>

      {/* Results Count */}
      <Show when={!loading()}>
        <div class="text-sm text-gray-500">
          Showing {showingFrom()} - {showingTo()} of {formatNumber(total())} entries
        </div>
      </Show>

      {/* Audit Log Table */}
      <Show when={!loading() && entries().length > 0}>
        <div class="overflow-hidden rounded-lg border border-gray-200 bg-white shadow-sm">
          <table class="min-w-full divide-y divide-gray-200">
            <thead class="bg-gray-50">
              <tr>
                <th
                  scope="col"
                  class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-gray-500"
                >
                  Time
                </th>
                <th
                  scope="col"
                  class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-gray-500"
                >
                  Event
                </th>
                <th
                  scope="col"
                  class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-gray-500"
                >
                  Path
                </th>
                <th
                  scope="col"
                  class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-gray-500"
                >
                  Operation
                </th>
                <th
                  scope="col"
                  class="px-4 py-3 text-left text-xs font-medium uppercase tracking-wider text-gray-500"
                >
                  Result
                </th>
                <th scope="col" class="relative px-4 py-3">
                  <span class="sr-only">Details</span>
                </th>
              </tr>
            </thead>
            <tbody class="divide-y divide-gray-200 bg-white">
              <For each={entries()}>
                {entry => (
                  <>
                    <tr
                      class={`cursor-pointer hover:bg-gray-50 ${!entry.allowed ? 'bg-red-50' : ''}`}
                      onClick={() => toggleExpand(entry.id)}
                    >
                      <td class="whitespace-nowrap px-4 py-3 text-sm text-gray-500">
                        {formatTimestamp(entry.timestamp)}
                      </td>
                      <td class="whitespace-nowrap px-4 py-3">
                        <span
                          class={`inline-flex rounded-full px-2 py-1 text-xs font-semibold ${getEventTypeColor(entry.event_type)}`}
                        >
                          {entry.event_type}
                        </span>
                      </td>
                      <td
                        class="max-w-xs truncate px-4 py-3 text-sm text-gray-900"
                        title={entry.path}
                      >
                        <code class="rounded bg-gray-100 px-1 py-0.5 text-xs">
                          {entry.path.length > 50 ? `...${entry.path.slice(-47)}` : entry.path}
                        </code>
                      </td>
                      <td class="whitespace-nowrap px-4 py-3 text-sm text-gray-500">
                        {entry.operation}
                      </td>
                      <td class="whitespace-nowrap px-4 py-3">
                        <span
                          class={`inline-flex rounded-full px-2 py-1 text-xs font-semibold ${
                            entry.allowed
                              ? 'bg-green-100 text-green-800'
                              : 'bg-red-100 text-red-800'
                          }`}
                        >
                          {entry.allowed ? 'Allowed' : 'Denied'}
                        </span>
                      </td>
                      <td class="whitespace-nowrap px-4 py-3 text-right text-sm">
                        <button class="text-blue-600 hover:text-blue-900">
                          {expandedEntry() === entry.id ? 'Hide' : 'Details'}
                        </button>
                      </td>
                    </tr>
                    <Show when={expandedEntry() === entry.id}>
                      <tr class="bg-gray-50">
                        <td colspan="6" class="px-4 py-4">
                          <dl class="grid grid-cols-2 gap-4 text-sm md:grid-cols-4">
                            <div>
                              <dt class="font-medium text-gray-500">Event ID</dt>
                              <dd class="mt-1 font-mono text-gray-900">{entry.id}</dd>
                            </div>
                            <div>
                              <dt class="font-medium text-gray-500">Tenant ID</dt>
                              <dd class="mt-1 font-mono text-gray-900">{entry.tenant_id}</dd>
                            </div>
                            <Show when={entry.session_id}>
                              <div>
                                <dt class="font-medium text-gray-500">Session ID</dt>
                                <dd class="mt-1 font-mono text-gray-900">{entry.session_id}</dd>
                              </div>
                            </Show>
                            <div>
                              <dt class="font-medium text-gray-500">Process ID</dt>
                              <dd class="mt-1 font-mono text-gray-900">{entry.pid}</dd>
                            </div>
                            <div class="col-span-2">
                              <dt class="font-medium text-gray-500">Full Path</dt>
                              <dd class="mt-1 break-all font-mono text-gray-900">{entry.path}</dd>
                            </div>
                            <Show when={entry.reason}>
                              <div class="col-span-2">
                                <dt class="font-medium text-gray-500">Reason</dt>
                                <dd class="mt-1 text-gray-900">{entry.reason}</dd>
                              </div>
                            </Show>
                            <Show when={entry.details}>
                              <div class="col-span-4">
                                <dt class="font-medium text-gray-500">Details</dt>
                                <dd class="mt-1">
                                  <pre class="overflow-auto rounded bg-gray-100 p-2 text-xs">
                                    {JSON.stringify(entry.details, null, 2)}
                                  </pre>
                                </dd>
                              </div>
                            </Show>
                          </dl>
                        </td>
                      </tr>
                    </Show>
                  </>
                )}
              </For>
            </tbody>
          </table>
        </div>
      </Show>

      {/* Empty State */}
      <Show when={!loading() && entries().length === 0}>
        <div class="rounded-lg border-2 border-dashed border-gray-300 p-12 text-center">
          <svg
            class="mx-auto h-12 w-12 text-gray-400"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
            />
          </svg>
          <h3 class="mt-2 text-sm font-medium text-gray-900">No audit logs found</h3>
          <p class="mt-1 text-sm text-gray-500">
            Try adjusting your filters or check back later for new events.
          </p>
        </div>
      </Show>

      {/* Pagination */}
      <Show when={!loading() && total() > limit()}>
        <div class="flex items-center justify-between border-t border-gray-200 bg-white px-4 py-3 sm:px-6">
          <div class="flex flex-1 justify-between sm:hidden">
            <button
              onClick={prevPage}
              disabled={offset() === 0}
              class="relative inline-flex items-center rounded-md border border-gray-300 bg-white px-4 py-2 text-sm font-medium text-gray-700 hover:bg-gray-50 disabled:cursor-not-allowed disabled:opacity-50"
            >
              Previous
            </button>
            <button
              onClick={nextPage}
              disabled={offset() + limit() >= total()}
              class="relative ml-3 inline-flex items-center rounded-md border border-gray-300 bg-white px-4 py-2 text-sm font-medium text-gray-700 hover:bg-gray-50 disabled:cursor-not-allowed disabled:opacity-50"
            >
              Next
            </button>
          </div>
          <div class="hidden sm:flex sm:flex-1 sm:items-center sm:justify-between">
            <div>
              <p class="text-sm text-gray-700">
                Page <span class="font-medium">{currentPage()}</span> of{' '}
                <span class="font-medium">{totalPages()}</span>
              </p>
            </div>
            <div>
              <nav
                class="isolate inline-flex -space-x-px rounded-md shadow-sm"
                aria-label="Pagination"
              >
                <button
                  onClick={prevPage}
                  disabled={offset() === 0}
                  class="relative inline-flex items-center rounded-l-md px-3 py-2 text-sm font-semibold text-gray-900 ring-1 ring-inset ring-gray-300 hover:bg-gray-50 disabled:cursor-not-allowed disabled:opacity-50"
                >
                  Previous
                </button>
                <button
                  onClick={nextPage}
                  disabled={offset() + limit() >= total()}
                  class="relative inline-flex items-center rounded-r-md px-3 py-2 text-sm font-semibold text-gray-900 ring-1 ring-inset ring-gray-300 hover:bg-gray-50 disabled:cursor-not-allowed disabled:opacity-50"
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

/**
 * Format large numbers with commas.
 */
function formatNumber(num: number): string {
  return num.toLocaleString('en-US');
}
