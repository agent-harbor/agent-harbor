/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FilterBar — Dropdown filters for repository and task status.
 *
 * WorkspaceSwitcher-style compact buttons with dropdown menus.
 * Click outside to dismiss. Keyboard: Escape to close.
 */

import { createSignal, For, Show } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

export interface FilterOption {
  value: string;
  label: string;
  color?: string;
  icon?: string;
}

export interface FilterBarProps {
  /** Available repository options */
  repos: FilterOption[];
  /** Current repo filter value */
  selectedRepo: string;
  /** Called when repo filter changes */
  onRepoChange: (value: string) => void;
  /** Available status options */
  statuses: FilterOption[];
  /** Current status filter value */
  selectedStatus: string;
  /** Called when status filter changes */
  onStatusChange: (value: string) => void;
}

// =============================================================================
// Sub-components
// =============================================================================

function FilterDropdown(props: {
  options: FilterOption[];
  selected: string;
  onChange: (value: string) => void;
  renderTrigger: (isOpen: boolean) => any;
  width?: string;
}) {
  const [isOpen, setIsOpen] = createSignal(false);

  return (
    <div class="relative">
      <button
        class="flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 font-mono text-[10px] text-secondary hover:bg-surface-hover/50 hover:text-heading transition-colors cursor-pointer border border-transparent hover:border-default"
        onClick={() => setIsOpen(v => !v)}
      >
        {props.renderTrigger(isOpen())}
        <svg
          class={`w-2.5 h-2.5 text-muted transition-transform ${isOpen() ? 'rotate-180' : ''}`}
          fill="none"
          stroke="currentColor"
          viewBox="0 0 24 24"
        >
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M19 9l-7 7-7-7"
          />
        </svg>
      </button>
      <Show when={isOpen()}>
        <div class="fixed inset-0 z-40" onClick={() => setIsOpen(false)} />
        <div
          class={`absolute top-full left-0 mt-1 z-50 rounded-lg border border-default bg-surface-page shadow-lg shadow-black/30 py-1 ${props.width ?? 'w-48'}`}
        >
          <For each={props.options}>
            {option => (
              <button
                class={`w-full text-left px-3 py-1.5 text-xs font-mono transition-colors cursor-pointer ${
                  props.selected === option.value
                    ? 'text-brand bg-brand/5'
                    : 'text-secondary hover:bg-surface-hover/50 hover:text-heading'
                }`}
                onClick={() => {
                  props.onChange(option.value);
                  setIsOpen(false);
                }}
              >
                <span class="flex items-center gap-2">
                  <Show when={option.color}>
                    <span class={`w-1.5 h-1.5 rounded-full ${option.color}`} />
                  </Show>
                  <Show when={option.icon}>
                    <span class="flex h-4 w-4 items-center justify-center rounded bg-brand/20 text-[7px] font-bold text-brand">
                      {option.icon}
                    </span>
                  </Show>
                  {option.label}
                  <Show when={props.selected === option.value}>
                    <span class="ml-auto text-brand">✓</span>
                  </Show>
                </span>
              </button>
            )}
          </For>
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Component
// =============================================================================

export function FilterBar(props: FilterBarProps) {
  const selectedRepo = () =>
    props.repos.find(r => r.value === props.selectedRepo) ?? props.repos[0];
  const selectedStatus = () =>
    props.statuses.find(s => s.value === props.selectedStatus) ?? props.statuses[0];

  return (
    <div class="flex items-center gap-2 mb-2 mt-1 text-[10px]">
      {/* Repo filter */}
      <FilterDropdown
        options={props.repos}
        selected={props.selectedRepo}
        onChange={props.onRepoChange}
        renderTrigger={() => (
          <>
            <span class="flex h-4 w-4 items-center justify-center rounded bg-brand/20 text-[7px] font-bold text-brand">
              {selectedRepo()?.icon ?? '✱'}
            </span>
            <span>{selectedRepo()?.label ?? 'All repos'}</span>
          </>
        )}
      />

      {/* Status filter */}
      <FilterDropdown
        options={props.statuses}
        selected={props.selectedStatus}
        onChange={props.onStatusChange}
        width="w-40"
        renderTrigger={() => (
          <>
            <span class={`w-1.5 h-1.5 rounded-full ${selectedStatus()?.color ?? 'bg-gray-400'}`} />
            <span>{selectedStatus()?.label ?? 'All status'}</span>
          </>
        )}
      />
    </div>
  );
}
