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
import { AdminApiError } from '~/services/admin/api';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { format, t, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import { useAdminApi } from '~/services/admin/context';

export interface AuditLogViewerProps {
  /** Optional tenant ID to pre-filter */
  tenantId?: string;
  /** Initial audit log data (for SSR) */
  initialData?: AuditLogResponse;
}

/**
 * Event type badge colors.
 */
/** Each event type's tone of the one `.chip` (app.css). */
const EVENT_TYPE_COLORS: Record<string, string> = {
  fs_access_decision: 'chip-brand',
  api_call: 'chip-success',
  login: 'chip-queued',
  logout: 'chip-neutral',
  permission_change: 'chip-waiting',
  default: 'chip-neutral',
};

export function AuditLogViewer(props: AuditLogViewerProps) {
  const api = useAdminApi();
  const [entries, setEntries] = createSignal<AuditLogEntry[]>(props.initialData?.entries ?? []);
  const [total, setTotal] = createSignal(props.initialData?.total ?? 0);
  const [loading, setLoading] = createSignal(!props.initialData);
  // A message, formatted when shown; the API's own error text is carried verbatim.
  const [error, setError] = createSignal<Msg | null>(null);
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
      const response = await api.queryAuditLogs(buildQuery());
      setEntries(response.entries);
      setTotal(response.total);
    } catch (err) {
      console.error('Failed to fetch audit logs:', err);
      if (err instanceof AdminApiError) {
        setError(verbatim(err.message));
      } else {
        setError(err instanceof Error ? verbatim(err.message) : t`Failed to load audit logs`);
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
    return color ?? defaultColor ?? 'chip-neutral';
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

      const response = await api.queryAuditLogs(query);

      // Build CSV content. The export is a machine-readable file, so its headers
      // and values stay English whatever the locale (specs/Localization.md
      // § Never-localized outputs).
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
      setError(err instanceof Error ? verbatim(err.message) : t`Failed to export audit logs`);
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

  /** "Showing 1 - 50 of 1,234 entries" above the table. */
  const showingSummary = () => {
    const from = showingFrom();
    const to = showingTo();
    const all = formatNumber(total());
    return format(
      t({
        comment: 'from and to are the first and last row shown; all is the total entry count.',
      })`Showing ${from} - ${to} of ${all} entries`,
    );
  };

  /** "Page 2 of 7" in the pager. */
  const pageSummary = () => {
    const page = currentPage();
    const pages = totalPages();
    return format(t`Page ${page} of ${pages}`);
  };

  return (
    <div class="space-y-6">
      {/* Header */}
      <div class="flex items-center justify-between">
        <div>
          <h2 class="text-xl font-semibold text-heading">{format(t`Security and admin events`)}</h2>
          <p class="mt-1 text-sm text-secondary">
            {format(
              t`Review security events, access decisions, and administrative actions across all tenants.`,
            )}
          </p>
        </div>
        <button
          onClick={() => void exportToCsv()}
          disabled={exporting() || entries().length === 0}
          class="inline-flex items-center rounded-lg border border-bdr bg-surface-overlay px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover disabled:opacity-50"
        >
          <Show
            when={!exporting()}
            fallback={
              <div class="me-2 h-4 w-4 animate-spin rounded-full border-2 border-bdr border-t-transparent" />
            }
          >
            <svg class="me-2 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M4 16v1a3 3 0 003 3h10a3 3 0 003-3v-1m-4-4l-4 4m0 0l-4-4m4 4V4"
              />
            </svg>
          </Show>
          {exporting() ? format(t`Exporting...`) : format(t`Export CSV`)}
        </button>
      </div>

      {/* Filters */}
      <div class={`rounded-lg border ${SESSION_CARD_SURFACE} p-4`}>
        <div class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-4">
          {/* Tenant Filter */}
          <Show when={!props.tenantId}>
            <div>
              <label class="block text-xs font-medium text-primary">{format(t`Tenant ID`)}</label>
              <input
                type="text"
                value={tenantFilter()}
                onInput={e => setTenantFilter(e.currentTarget.value)}
                placeholder={format(t`Filter by tenant...`)}
                class="input mt-1 block w-full px-3 text-sm"
              />
            </div>
          </Show>

          {/* Session Filter */}
          <div>
            <label class="block text-xs font-medium text-primary">{format(t`Session ID`)}</label>
            <input
              type="text"
              value={sessionFilter()}
              onInput={e => setSessionFilter(e.currentTarget.value)}
              placeholder={format(t`Filter by session...`)}
              class="input mt-1 block w-full px-3 text-sm"
            />
          </div>

          {/* Event Type Filter */}
          <div>
            <label class="block text-xs font-medium text-primary">{format(t`Event Type`)}</label>
            <div class="relative">
              <select
                value={eventTypeFilter()}
                onChange={e => setEventTypeFilter(e.currentTarget.value)}
                class="appearance-none cursor-pointer mt-1 block w-full rounded-lg border border-bdr bg-surface-hover text-primary placeholder-muted px-3 py-2 pe-8 text-sm focus:border-brand/50 focus-ring focus:outline-none"
              >
                <option value="">{format(t`All Types`)}</option>
                <option value="fs_access_decision">{format(t`FS Access Decision`)}</option>
                <option value="api_call">{format(t`API Call`)}</option>
                <option value="login">{format(t`Login`)}</option>
                <option value="logout">{format(t`Logout`)}</option>
                <option value="permission_change">{format(t`Permission Change`)}</option>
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

          {/* Path Filter */}
          <div>
            <label class="block text-xs font-medium text-primary">
              {format(t`Path (contains)`)}
            </label>
            <input
              type="text"
              value={pathFilter()}
              onInput={e => setPathFilter(e.currentTarget.value)}
              placeholder={format(t`Filter by path...`)}
              class="input mt-1 block w-full px-3 text-sm"
            />
          </div>

          {/* Start Date */}
          <div>
            <label class="block text-xs font-medium text-primary">{format(t`Start Date`)}</label>
            <input
              type="datetime-local"
              value={startDate()}
              onInput={e => setStartDate(e.currentTarget.value)}
              class="input mt-1 block w-full px-3 text-sm"
            />
          </div>

          {/* End Date */}
          <div>
            <label class="block text-xs font-medium text-primary">{format(t`End Date`)}</label>
            <input
              type="datetime-local"
              value={endDate()}
              onInput={e => setEndDate(e.currentTarget.value)}
              class="input mt-1 block w-full px-3 text-sm"
            />
          </div>

          {/* Denied Only */}
          <div class="flex items-end">
            <label class="flex items-center space-x-2">
              <input
                type="checkbox"
                checked={deniedOnly()}
                onChange={e => setDeniedOnly(e.currentTarget.checked)}
                class="rounded border-bdr text-brand"
              />
              <span class="text-sm text-primary">{format(t`Denied only`)}</span>
            </label>
          </div>

          {/* Filter Actions */}
          <div class="flex items-end space-x-2">
            <button onClick={applyFilters} class="btn btn-primary">
              {format(t`Apply`)}
            </button>
            <button
              onClick={clearFilters}
              class="rounded-lg border border-bdr bg-surface-hover px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover"
            >
              {format(t({ ctx: 'verb' })`Clear`)}
            </button>
          </div>
        </div>
      </div>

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
        <div class="flex items-center justify-center py-12">
          <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
          <span class="ms-2 text-secondary">{format(t`Loading audit logs...`)}</span>
        </div>
      </Show>

      {/* Results Count */}
      <Show when={!loading()}>
        <div class="text-sm text-secondary">{showingSummary()}</div>
      </Show>

      {/* Audit Log Table */}
      <Show when={!loading() && entries().length > 0}>
        <div class={`overflow-hidden rounded-lg border ${SESSION_CARD_SURFACE}`}>
          <table class="min-w-full divide-y divide-bdr-subtle">
            <thead class="bg-surface-hover">
              <tr>
                <th
                  scope="col"
                  class="px-4 py-3 text-start text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  {format(t`Time`)}
                </th>
                <th
                  scope="col"
                  class="px-4 py-3 text-start text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  {format(t`Event`)}
                </th>
                <th
                  scope="col"
                  class="px-4 py-3 text-start text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  {format(t`Path`)}
                </th>
                <th
                  scope="col"
                  class="px-4 py-3 text-start text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  {format(t`Operation`)}
                </th>
                <th
                  scope="col"
                  class="px-4 py-3 text-start text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  {format(t`Result`)}
                </th>
                <th scope="col" class="relative px-4 py-3">
                  <span class="sr-only">{format(t`Details`)}</span>
                </th>
              </tr>
            </thead>
            <tbody class="divide-y divide-bdr-subtle bg-surface-overlay">
              <For each={entries()}>
                {entry => (
                  <>
                    <tr
                      class={`cursor-pointer hover:bg-surface-hover/50 ${!entry.allowed ? 'bg-status-error/5' : ''}`}
                      onClick={() => toggleExpand(entry.id)}
                    >
                      <td class="whitespace-nowrap px-4 py-3 text-sm text-secondary">
                        {formatTimestamp(entry.timestamp)}
                      </td>
                      <td class="whitespace-nowrap px-4 py-3">
                        <span class={`chip ${getEventTypeColor(entry.event_type)}`} dir="ltr">
                          {entry.event_type}
                        </span>
                      </td>
                      <td
                        class="max-w-xs truncate px-4 py-3 text-sm text-heading"
                        title={entry.path}
                      >
                        <code
                          class="rounded bg-surface-hover px-1 py-0.5 text-xs text-primary"
                          dir="ltr"
                        >
                          {entry.path.length > 50 ? `...${entry.path.slice(-47)}` : entry.path}
                        </code>
                      </td>
                      <td class="whitespace-nowrap px-4 py-3 text-sm text-secondary">
                        {entry.operation}
                      </td>
                      <td class="whitespace-nowrap px-4 py-3">
                        <span class={`chip ${entry.allowed ? 'chip-success' : 'chip-error'}`}>
                          {entry.allowed ? format(t`Allowed`) : format(t`Denied`)}
                        </span>
                      </td>
                      <td class="whitespace-nowrap px-4 py-3 text-end text-sm">
                        <button class="text-brand hover:text-brand">
                          {expandedEntry() === entry.id ? format(t`Hide`) : format(t`Details`)}
                        </button>
                      </td>
                    </tr>
                    <Show when={expandedEntry() === entry.id}>
                      <tr class="bg-surface-hover">
                        <td colspan="6" class="px-4 py-4">
                          <dl class="grid grid-cols-2 gap-4 text-sm md:grid-cols-4">
                            <div>
                              <dt class="font-medium text-secondary">{format(t`Event ID`)}</dt>
                              <dd class="mt-1 font-mono text-heading">{entry.id}</dd>
                            </div>
                            <div>
                              <dt class="font-medium text-secondary">{format(t`Tenant ID`)}</dt>
                              <dd class="mt-1 font-mono text-heading" dir="ltr">
                                {entry.tenant_id}
                              </dd>
                            </div>
                            <Show when={entry.session_id}>
                              <div>
                                <dt class="font-medium text-secondary">{format(t`Session ID`)}</dt>
                                <dd class="mt-1 font-mono text-heading" dir="ltr">
                                  {entry.session_id}
                                </dd>
                              </div>
                            </Show>
                            <div>
                              <dt class="font-medium text-secondary">{format(t`Process ID`)}</dt>
                              <dd class="mt-1 font-mono text-heading">{entry.pid}</dd>
                            </div>
                            <div class="col-span-2">
                              <dt class="font-medium text-secondary">{format(t`Full Path`)}</dt>
                              <dd class="mt-1 break-all font-mono text-heading" dir="ltr">
                                {entry.path}
                              </dd>
                            </div>
                            <Show when={entry.reason}>
                              <div class="col-span-2">
                                <dt class="font-medium text-secondary">{format(t`Reason`)}</dt>
                                <dd class="mt-1 text-heading" dir="auto">
                                  {entry.reason}
                                </dd>
                              </div>
                            </Show>
                            <Show when={entry.details}>
                              <div class="col-span-4">
                                <dt class="font-medium text-secondary">{format(t`Details`)}</dt>
                                <dd class="mt-1">
                                  <pre
                                    class="overflow-auto rounded bg-surface-hover p-2 text-xs text-primary"
                                    dir="ltr"
                                  >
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
              d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
            />
          </svg>
          <h3 class="mt-2 text-sm font-medium text-heading">{format(t`No audit logs found`)}</h3>
          <p class="mt-1 text-sm text-secondary">
            {format(t`Try adjusting your filters or check back later for new events.`)}
          </p>
        </div>
      </Show>

      {/* Pagination */}
      <Show when={!loading() && total() > limit()}>
        <div class="flex items-center justify-between border-t border-bdr bg-surface-overlay px-4 py-3 sm:px-6">
          <div class="flex flex-1 justify-between sm:hidden">
            <button
              onClick={prevPage}
              disabled={offset() === 0}
              class="relative inline-flex items-center rounded-lg border border-bdr bg-surface-overlay px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
            >
              {format(t`Previous`)}
            </button>
            <button
              onClick={nextPage}
              disabled={offset() + limit() >= total()}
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
                  onClick={prevPage}
                  disabled={offset() === 0}
                  class="relative inline-flex items-center rounded-s-md px-3 py-2 text-sm font-semibold text-primary ring-1 ring-inset ring-bdr hover:bg-surface-hover disabled:cursor-not-allowed disabled:opacity-50"
                >
                  {format(t`Previous`)}
                </button>
                <button
                  onClick={nextPage}
                  disabled={offset() + limit() >= total()}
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

/**
 * Format large numbers with commas.
 */
function formatNumber(num: number): string {
  return num.toLocaleString('en-US');
}
