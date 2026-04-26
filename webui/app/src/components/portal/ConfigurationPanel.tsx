/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 13: Configuration Panel Component
 *
 * Searchable configuration table with inline editing, source badges,
 * section grouping, and reset-to-default functionality.
 *
 * **Architecture Pattern**: Pure view component following MVVM. All business
 * logic lives in the ViewModel (config-vm.ts). The component only handles
 * rendering and user interaction.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Dark surface backgrounds
 * - Source colors: gray (default), red (system), blue (user), green (repo), amber (env)
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import {
  getSourceBadgeColor,
  getSourceLabel,
  formatConfigValue,
  groupBySection,
  filterConfig,
  validateConfigValue,
  type ConfigEntry,
  type ConfigSource,
} from '~/viewmodel/config-vm';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the ConfigurationPanel component.
 */
export interface ConfigurationPanelProps {
  /** Array of configuration entries */
  entries: ConfigEntry[];
  /** Callback when a config value is updated */
  onUpdate?: (key: string, value: string) => void;
  /** Callback when a config value is reset to default */
  onReset?: (key: string) => void;
  /** Whether the panel is in a loading state */
  loading?: boolean;
}

// =============================================================================
// Color mapping helpers (View layer responsibility)
// =============================================================================

function sourceBadgeClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'muted':
      return 'bg-surface-hover/50 text-secondary border-default';
    case 'error':
      return 'bg-red-400/10 text-red-400 border-red-400/20';
    case 'info':
      return 'bg-blue-400/10 text-blue-400 border-blue-400/20';
    case 'success':
      return 'bg-emerald-400/10 text-emerald-400 border-emerald-400/20';
    case 'warning':
      return 'bg-amber-400/10 text-amber-400 border-amber-400/20';
    default:
      return 'bg-surface-hover text-secondary border-default';
  }
}

// =============================================================================
// Sub-components
// =============================================================================

function SourceBadge(props: { source: ConfigSource }): JSX.Element {
  const color = () => getSourceBadgeColor(props.source);
  const label = () => getSourceLabel(props.source);

  return (
    <span
      class={`text-[10px] px-1.5 py-0.5 rounded-full border ${sourceBadgeClass(color())}`}
      data-testid={`source-badge-${props.source}`}
    >
      {label()}
    </span>
  );
}

function ConfigRow(props: {
  entry: ConfigEntry;
  onUpdate?: (key: string, value: string) => void;
  onReset?: (key: string) => void;
}): JSX.Element {
  const [editing, setEditing] = createSignal(false);
  const [editValue, setEditValue] = createSignal(props.entry.value);
  const [error, setError] = createSignal<string | undefined>();

  const startEdit = () => {
    if (!props.entry.editable) return;
    setEditValue(props.entry.value);
    setError(undefined);
    setEditing(true);
  };

  const cancelEdit = () => {
    setEditing(false);
    setError(undefined);
  };

  const submitEdit = () => {
    const result = validateConfigValue(props.entry, editValue());
    if (!result.valid) {
      setError(result.error);
      return;
    }
    props.onUpdate?.(props.entry.key, editValue());
    setEditing(false);
    setError(undefined);
  };

  const handleKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'Enter') submitEdit();
    if (e.key === 'Escape') cancelEdit();
  };

  const displayValue = () => formatConfigValue(props.entry);
  const keyParts = () => {
    const dotIndex = props.entry.key.indexOf('.');
    if (dotIndex < 0) return { section: '', name: props.entry.key };
    return {
      section: props.entry.key.slice(0, dotIndex),
      name: props.entry.key.slice(dotIndex + 1),
    };
  };

  return (
    <div
      class="flex items-center gap-3 py-2 px-3 border-b border-default/50 last:border-b-0 group hover:bg-white/[0.02]"
      data-testid={`config-row-${props.entry.key}`}
    >
      {/* Key */}
      <div class="flex-shrink-0 w-48 min-w-0">
        <div class="text-sm font-mono text-primary truncate" title={props.entry.key}>
          {keyParts().name}
        </div>
        <Show when={props.entry.description}>
          <div class="text-[10px] text-muted truncate" title={props.entry.description}>
            {props.entry.description}
          </div>
        </Show>
      </div>

      {/* Value (editable or display) */}
      <div class="flex-1 min-w-0">
        <Show
          when={editing()}
          fallback={
            <Show
              when={props.entry.type === 'enum' && props.entry.enumValues}
              fallback={
                <button
                  onClick={startEdit}
                  disabled={!props.entry.editable}
                  class={`text-sm font-mono text-left truncate w-full ${
                    props.entry.editable
                      ? 'text-primary hover:text-cyan-400 cursor-pointer'
                      : 'text-muted cursor-not-allowed'
                  }`}
                  title={props.entry.editable ? 'Click to edit' : 'Read-only (admin-enforced)'}
                  data-testid="config-value"
                >
                  {displayValue()}
                </button>
              }
            >
              <div class="relative">
                <select
                  disabled={!props.entry.editable}
                  value={props.entry.value}
                  onChange={e => props.onUpdate?.(props.entry.key, e.currentTarget.value)}
                  class={`appearance-none text-sm font-mono bg-transparent border border-default/50 rounded px-1 py-0.5 pr-6 ${
                    props.entry.editable
                      ? 'text-primary cursor-pointer'
                      : 'text-muted cursor-not-allowed'
                  }`}
                  data-testid="config-enum-select"
                >
                  <For each={props.entry.enumValues}>
                    {val => <option value={val}>{val}</option>}
                  </For>
                </select>
                <svg
                  class="pointer-events-none absolute right-1 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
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
            </Show>
          }
        >
          <div class="flex items-center gap-1">
            <input
              type="text"
              value={editValue()}
              onInput={e => setEditValue(e.currentTarget.value)}
              onKeyDown={handleKeyDown}
              class="flex-1 text-sm font-mono bg-black/20 border border-cyan-400/30 rounded px-2 py-0.5 text-primary focus:outline-none focus:border-cyan-400/60"
              autofocus
              data-testid="config-edit-input"
            />
            <button
              onClick={submitEdit}
              class="text-xs text-emerald-400 hover:text-emerald-300 px-1"
            >
              Save
            </button>
            <button onClick={cancelEdit} class="text-xs text-muted hover:text-primary px-1">
              Cancel
            </button>
          </div>
          <Show when={error()}>
            <div class="text-[10px] text-red-400 mt-0.5">{error()}</div>
          </Show>
        </Show>
      </div>

      {/* Source badge */}
      <SourceBadge source={props.entry.source} />

      {/* Read-only indicator */}
      <Show when={!props.entry.editable}>
        <span class="text-[10px] text-muted" title="Admin-enforced value">
          <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <rect x="3" y="11" width="18" height="11" rx="2" ry="2" stroke-width="2" />
            <path d="M7 11V7a5 5 0 0110 0v4" stroke-width="2" />
          </svg>
        </span>
      </Show>

      {/* Reset button */}
      <Show when={props.entry.editable && props.entry.source !== 'default' && props.onReset}>
        <button
          onClick={() => props.onReset?.(props.entry.key)}
          class="text-xs text-muted hover:text-red-400 transition-colors opacity-0 group-hover:opacity-100"
          title="Reset to default"
          data-testid="reset-button"
        >
          <svg class="w-3.5 h-3.5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M4 4v5h.582m15.356 2A8.001 8.001 0 004.582 9m0 0H9m11 11v-5h-.581m0 0a8.003 8.003 0 01-15.357-2m15.357 2H15"
            />
          </svg>
        </button>
      </Show>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * Configuration Panel.
 *
 * Displays all configuration with:
 * - Search bar for filtering
 * - Grouped by section (database, auth, billing, general)
 * - Each row: key, editable value, source badge, description
 * - Reset to default button per entry
 * - Read-only lock icon for admin-enforced values
 */
export function ConfigurationPanel(props: ConfigurationPanelProps): JSX.Element {
  const [searchQuery, setSearchQuery] = createSignal('');

  const filteredEntries = () => filterConfig(props.entries, searchQuery());
  const groupedEntries = () => groupBySection(filteredEntries());
  const sectionNames = () => Array.from(groupedEntries().keys()).sort();

  return (
    <div class="w-full" data-testid="configuration-panel">
      {/* Search bar */}
      <div class="mb-3">
        <div class="relative">
          <svg
            class="absolute left-3 top-1/2 -translate-y-1/2 w-4 h-4 text-muted"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <circle cx="11" cy="11" r="8" stroke-width="2" />
            <path stroke-linecap="round" stroke-width="2" d="M21 21l-4.35-4.35" />
          </svg>
          <input
            type="text"
            placeholder="Search configuration..."
            value={searchQuery()}
            onInput={e => setSearchQuery(e.currentTarget.value)}
            class="w-full pl-9 pr-3 py-2 text-sm bg-surface-hover border border-default rounded-lg text-primary placeholder:text-muted focus:outline-none focus:border-cyan-400/50"
            data-testid="config-search"
          />
        </div>
      </div>

      {/* Grouped entries */}
      <div class="space-y-4">
        <For each={sectionNames()}>
          {section => {
            const entries = () => groupedEntries().get(section) || [];
            return (
              <div
                class="rounded-lg border border-default overflow-hidden"
                data-testid={`config-section-${section}`}
              >
                {/* Section header */}
                <div class="px-3 py-2 bg-surface-hover/50 border-b border-default">
                  <span class="text-xs font-medium text-secondary capitalize">{section}</span>
                  <span class="text-[10px] text-muted ml-2">{entries().length} entries</span>
                </div>
                {/* Entries */}
                <For each={entries()}>
                  {entry => (
                    <ConfigRow
                      entry={entry}
                      {...(props.onUpdate ? { onUpdate: props.onUpdate } : {})}
                      {...(props.onReset ? { onReset: props.onReset } : {})}
                    />
                  )}
                </For>
              </div>
            );
          }}
        </For>
      </div>

      {/* Empty state */}
      <Show when={filteredEntries().length === 0 && !props.loading}>
        <div class="text-center py-8 text-muted text-sm">
          {searchQuery()
            ? `No configuration entries matching "${searchQuery()}"`
            : 'No configuration entries available'}
        </div>
      </Show>

      {/* Loading state */}
      <Show when={props.loading}>
        <div class="text-center py-8 text-muted text-sm animate-pulse">
          Loading configuration...
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default ConfigurationPanel;
