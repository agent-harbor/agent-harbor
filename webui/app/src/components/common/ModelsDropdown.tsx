/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ModelsDropdown — Model/agent selector with instance counters and arena modes.
 *
 * Features:
 * - Multi-select with per-model instance counters (+/-)
 * - Selected models shown as badges with inline +/-/x controls
 * - Arena modes at the top of the dropdown (mutually exclusive with models)
 * - Compact mode for use inside InstructionsCard action bar
 * - Click outside to close
 */

import { createEffect, createMemo, createSignal, For, Show, onCleanup } from 'solid-js';

import { Icon } from './Icon';

// =============================================================================
// Types
// =============================================================================

export type ModelEntry = {
  count: number;
  model: string;
};

export interface ModelsDropdownProps {
  /** Available models (from API). Arena options should be prefixed with ⚔ */
  availableModels?: string[];
  /** Currently selected models with instance counts */
  selectedModels?: ModelEntry[];
  /** Callback when selection changes */
  onSelectionChange?: (models: ModelEntry[]) => void;
  /** Compact mode for InstructionsCard action bar */
  compact?: boolean;
  /** Placeholder text when no models selected */
  placeholder?: string;
}

// =============================================================================
// Helpers
// =============================================================================

const isArenaMode = (model: string) => model.startsWith('⚔');

// =============================================================================
// Sub-components
// =============================================================================

type ModelItemHandlers = {
  increment: (model: ModelEntry) => void;
  decrement: (model: ModelEntry) => void;
  reset: (model: ModelEntry) => void;
};

const ModelBadge = (props: { model: ModelEntry } & ModelItemHandlers) => (
  <li class="flex items-center gap-0.5 rounded-full border border-brand/30 bg-surface-overlay px-1.5 py-0.5">
    <Show
      when={!isArenaMode(props.model.model)}
      fallback={<span class="text-[10px] font-bold text-yellow-400">⚔</span>}
    >
      {/* Inline text-based counter for compact badge */}
      <button
        type="button"
        class="flex h-4 w-4 items-center justify-center rounded-full text-[10px] font-bold text-muted hover:text-primary hover:bg-surface-hover transition-colors cursor-pointer"
        onClick={() => props.decrement(props.model)}
        aria-label="Decrease count"
      >
        −
      </button>
      <span class="text-[11px] font-bold text-brand min-w-[1ch] text-center">
        {props.model.count}
      </span>
      <button
        type="button"
        class="flex h-4 w-4 items-center justify-center rounded-full text-[10px] font-bold text-muted hover:text-primary hover:bg-surface-hover transition-colors cursor-pointer"
        onClick={() => props.increment(props.model)}
        aria-label="Increase count"
      >
        +
      </button>
    </Show>
    <span class="text-[11px] font-medium text-secondary px-0.5">
      {props.model.model.replace(/^⚔\s*/, '')}
    </span>
    <button
      type="button"
      class="flex h-4 w-4 items-center justify-center rounded-full text-[10px] text-muted hover:text-red-400 transition-colors cursor-pointer"
      onClick={() => props.reset(props.model)}
      aria-label="Remove model"
    >
      ×
    </button>
  </li>
);

const ModelOption = (props: { model: ModelEntry; isArena: boolean } & ModelItemHandlers) => (
  <li
    role="option"
    aria-selected={props.model.count > 0}
    class={`
      group flex items-center gap-2 bg-surface-overlay px-3 py-2
      hover:bg-surface-hover cursor-pointer
      ${props.model.count > 0 ? 'bg-brand/5' : ''}
    `}
    onClick={() => {
      if (props.isArena) {
        if (props.model.count === 0) props.increment(props.model);
        else props.reset(props.model);
      }
    }}
  >
    <Show
      when={!props.isArena}
      fallback={
        <span class="w-6 text-center text-[14px] font-bold text-yellow-400">
          {props.model.count > 0 ? '⚔' : '○'}
        </span>
      }
    >
      {/* +/- counter for regular models */}
      <div class="flex items-center gap-1">
        <button
          type="button"
          class="flex h-6 w-6 items-center justify-center rounded border border-default bg-surface-hover text-sm font-bold text-secondary hover:border-brand/50 hover:text-primary transition-colors cursor-pointer"
          onClick={e => {
            e.stopPropagation();
            props.decrement(props.model);
          }}
          aria-label="Decrease count"
        >
          −
        </button>
        <span class="w-6 text-center text-sm font-medium text-brand">{props.model.count}</span>
        <button
          type="button"
          class="flex h-6 w-6 items-center justify-center rounded border border-default bg-surface-hover text-sm font-bold text-secondary hover:border-brand/50 hover:text-primary transition-colors cursor-pointer"
          onClick={e => {
            e.stopPropagation();
            props.increment(props.model);
          }}
          aria-label="Increase count"
        >
          +
        </button>
      </div>
    </Show>
    <span
      class={`text-sm font-medium ${props.isArena ? 'text-yellow-400' : 'text-secondary'} group-hover:text-primary`}
    >
      {props.model.model.replace(/^⚔\s*/, '')}
    </span>
  </li>
);

// =============================================================================
// Component
// =============================================================================

export const ModelsDropdown = (props: ModelsDropdownProps) => {
  const [isOpen, setIsOpen] = createSignal(false);

  // Internal state — initialized from props, then managed locally
  const buildModels = () =>
    (props.availableModels ?? ['Claude Opus 4.6', 'Claude Sonnet 4.6', 'Claude Haiku 4.5']).map(
      m => {
        const existing = props.selectedModels?.find(s => s.model === m);
        return { count: existing?.count ?? 0, model: m };
      },
    );

  const [models, setModels] = createSignal<ModelEntry[]>(buildModels());

  let dropdownRef: Element;

  const updateModel = (name: string, updater: (count: number) => number) => {
    setModels(prev => {
      const isArena = isArenaMode(name);
      return prev.map(m => {
        if (m.model === name) {
          return { ...m, count: Math.max(0, updater(m.count)) };
        }
        // Arena exclusivity: selecting arena deselects all models, selecting a model deselects arena
        if (isArena && !isArenaMode(m.model)) {
          return { ...m, count: 0 };
        }
        if (!isArena && isArenaMode(m.model)) {
          return { ...m, count: 0 };
        }
        return m;
      });
    });
    // Notify parent
    const selected = models().filter(m => m.count > 0);
    props.onSelectionChange?.(selected);
  };

  const incrementModelCount = (model: ModelEntry) => {
    if (isArenaMode(model.model)) {
      // Arena mode: toggle to 1 (exclusive)
      updateModel(model.model, () => 1);
    } else {
      updateModel(model.model, c => c + 1);
    }
  };
  const decrementModelCount = (model: ModelEntry) => updateModel(model.model, c => c - 1);
  const resetModelCount = (model: ModelEntry) => updateModel(model.model, () => 0);

  const selectedModels = createMemo(() => models().filter(model => model.count > 0));
  const hasSelectedModels = createMemo(() => selectedModels().length > 0);

  const arenaModels = createMemo(() => models().filter(m => isArenaMode(m.model)));
  const regularModels = createMemo(() => models().filter(m => !isArenaMode(m.model)));

  createEffect(() => {
    if (!isOpen()) return;
    const handleClickOutside = (event: MouseEvent) => {
      if (!dropdownRef) return;
      if (!event.composedPath().includes(dropdownRef)) {
        setIsOpen(false);
      }
    };
    window.addEventListener('click', handleClickOutside);
    onCleanup(() => window.removeEventListener('click', handleClickOutside));
  });

  const compact = () => props.compact ?? false;
  const [filterText, setFilterText] = createSignal('');
  let filterInputRef: HTMLInputElement | undefined;

  const filteredArenaModels = createMemo(() =>
    arenaModels().filter(m => m.model.toLowerCase().includes(filterText().toLowerCase())),
  );
  const filteredRegularModels = createMemo(() =>
    regularModels().filter(m => m.model.toLowerCase().includes(filterText().toLowerCase())),
  );

  const openDropdown = () => {
    setIsOpen(true);
    setFilterText('');
    // Focus input after DOM update
    requestAnimationFrame(() => filterInputRef?.focus());
  };

  return (
    <section
      ref={el => {
        dropdownRef = el;
      }}
      aria-label="Model selection"
      class={`relative ${compact() ? 'w-full' : 'w-fit min-w-[431px]'}`}
    >
      {/* Control area — clicking anywhere opens dropdown */}
      <div
        classList={{
          'items-start': hasSelectedModels(),
          'items-center': !hasSelectedModels(),
        }}
        class={`flex gap-2 rounded-lg border border-default bg-surface-card cursor-pointer ${compact() ? 'px-2 py-0.5' : 'px-3 py-1'} ${isOpen() ? 'border-brand/50 ring-1 ring-brand/20' : 'hover:border-default'}`}
        role="group"
        aria-label="Selected models"
        onClick={e => {
          // Don't toggle if clicking a badge button
          if ((e.target as HTMLElement).closest('button')) return;
          if (!isOpen()) openDropdown();
        }}
      >
        <Icon aria-hidden="true" variant="models" as="div" wrapperSize={compact() ? 'sm' : 'md'} />
        <ul
          class="m-0 flex flex-1 list-none flex-wrap items-center gap-1 p-0"
          aria-label="Selected models"
        >
          <Show
            when={hasSelectedModels()}
            fallback={
              <li
                class={`${compact() ? 'text-[10px]' : 'text-[14px]'} leading-normal font-medium tracking-[-0.14px] text-muted`}
                aria-hidden="true"
              >
                {props.placeholder ?? 'Models'}
              </li>
            }
          >
            <For each={selectedModels()}>
              {model => (
                <ModelBadge
                  model={model}
                  increment={incrementModelCount}
                  decrement={decrementModelCount}
                  reset={resetModelCount}
                />
              )}
            </For>
          </Show>
        </ul>
        <Icon
          as="button"
          variant="arrow-down"
          wrapperSize={compact() ? 'sm' : 'md'}
          type="button"
          aria-label={isOpen() ? 'Hide model list' : 'Show model list'}
          aria-expanded={isOpen()}
          aria-haspopup="listbox"
          onClick={e => {
            e.stopPropagation();
            if (isOpen()) setIsOpen(false);
            else openDropdown();
          }}
          iconProps={{ 'aria-hidden': 'true' }}
          wrapperClass="ml-auto transition-transform duration-200"
          wrapperClassList={{
            'rotate-180': isOpen(),
          }}
        />
      </div>
      <Show when={isOpen()}>
        <ul
          class="absolute right-0 left-0 z-10 mt-1 list-none rounded-lg border border-default bg-surface-overlay p-0 shadow-lg shadow-black/30"
          aria-label="Available models"
          role="listbox"
        >
          {/* Filter input */}
          <li class="p-2 border-b border-default">
            <input
              ref={filterInputRef}
              type="text"
              value={filterText()}
              onInput={e => setFilterText(e.currentTarget.value)}
              placeholder="Type to filter..."
              class="w-full bg-surface-card border border-default rounded px-2 py-1 text-[12px] text-primary placeholder-muted outline-none focus:border-brand/50"
            />
          </li>
          {/* Arena modes section */}
          <Show when={filteredArenaModels().length > 0}>
            <For each={filteredArenaModels()}>
              {model => (
                <ModelOption
                  model={model}
                  isArena={true}
                  increment={incrementModelCount}
                  decrement={decrementModelCount}
                  reset={resetModelCount}
                />
              )}
            </For>
            <li class="mx-2 border-t border-default" aria-hidden="true" />
          </Show>
          {/* Regular models */}
          <For
            each={filteredRegularModels()}
            fallback={
              <li class="p-2 text-[14px] leading-normal font-medium tracking-[-0.14px] text-muted">
                No models found
              </li>
            }
          >
            {model => (
              <ModelOption
                model={model}
                isArena={false}
                increment={incrementModelCount}
                decrement={decrementModelCount}
                reset={resetModelCount}
              />
            )}
          </For>
        </ul>
      </Show>
    </section>
  );
};
