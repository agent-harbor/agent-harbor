/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ModelsDropdown — Model/agent selector with keyboard navigation,
 * instance counters, arena modes, and dynamic dropdown positioning.
 *
 * Keyboard shortcuts (matching TUI agent selector):
 * - Click or type to open dropdown with filter input
 * - Type to filter models (fuzzy matching)
 * - Up/Down arrows navigate highlighted item
 * - Enter toggles highlighted model (adds with count 1, or removes)
 * - Left/Right arrows decrement/increment count for highlighted item
 * - Escape closes dropdown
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

const ModelBadge = (props: { model: ModelEntry } & ModelItemHandlers) => {
  const isArena = () => isArenaMode(props.model.model);
  return (
    <li
      class={`flex items-center gap-0.5 rounded-full px-1.5 py-0.5 ${isArena() ? 'border border-yellow-500/30 bg-yellow-900/10' : 'border border-brand/30 bg-surface-overlay'}`}
    >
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
      <span
        class={`text-[11px] font-medium px-0.5 ${isArena() ? 'text-yellow-400' : 'text-secondary'}`}
      >
        {props.model.model.replace(/^⚔\s*/, '')}
      </span>
      <button
        type="button"
        class="flex h-4 w-4 items-center justify-center rounded-full text-[10px] text-muted hover:text-red-400 transition-colors cursor-pointer"
        onClick={() => props.reset(props.model)}
        aria-label="Remove"
      >
        ×
      </button>
    </li>
  );
};

// =============================================================================
// Component
// =============================================================================

export const ModelsDropdown = (props: ModelsDropdownProps) => {
  const [isOpen, setIsOpen] = createSignal(false);
  const [filterText, setFilterText] = createSignal('');
  const [highlightedIndex, setHighlightedIndex] = createSignal(0);
  const [dropdownPosition, setDropdownPosition] = createSignal<'below' | 'above'>('below');

  let filterInputRef: HTMLInputElement | undefined;
  let controlRef: HTMLDivElement | undefined;
  let dropdownRef: Element;

  // Internal state — initialized from props
  const buildModels = () =>
    (props.availableModels ?? ['Claude Opus 4.6', 'Claude Sonnet 4.6', 'Claude Haiku 4.5']).map(
      m => {
        const existing = props.selectedModels?.find(s => s.model === m);
        return { count: existing?.count ?? 0, model: m };
      },
    );

  const [models, setModels] = createSignal<ModelEntry[]>(buildModels());

  const ARENA_MIN_COUNT = 2; // Arena spawns a pair of agents minimum

  const updateModel = (name: string, updater: (count: number) => number) => {
    setModels(prev => {
      const isArena = isArenaMode(name);
      return prev.map(m => {
        if (m.model === name) {
          let newCount = updater(m.count);
          // Arena: enforce minimum of 2 (a pair), or 0 (deselected)
          if (isArenaMode(m.model) && newCount > 0 && newCount < ARENA_MIN_COUNT) {
            newCount = ARENA_MIN_COUNT;
          }
          return { ...m, count: Math.max(0, newCount) };
        }
        if (isArena && !isArenaMode(m.model)) return { ...m, count: 0 };
        if (!isArena && isArenaMode(m.model)) return { ...m, count: 0 };
        return m;
      });
    });
    props.onSelectionChange?.(models().filter(m => m.count > 0));
  };

  const incrementModelCount = (model: ModelEntry) => updateModel(model.model, c => c + 1);
  const decrementModelCount = (model: ModelEntry) => {
    if (isArenaMode(model.model) && model.count <= ARENA_MIN_COUNT) {
      // Decrementing below minimum removes the arena selection entirely
      updateModel(model.model, () => 0);
    } else {
      updateModel(model.model, c => c - 1);
    }
  };
  const resetModelCount = (model: ModelEntry) => updateModel(model.model, () => 0);

  const selectedModels = createMemo(() => models().filter(m => m.count > 0));
  const hasSelectedModels = createMemo(() => selectedModels().length > 0);

  // Filtered list (all models, filtered by text)
  const filteredModels = createMemo(() =>
    models().filter(m => m.model.toLowerCase().includes(filterText().toLowerCase())),
  );

  // Calculate dropdown position based on viewport space
  const calculatePosition = () => {
    if (!controlRef) return;
    const rect = controlRef.getBoundingClientRect();
    const spaceBelow = window.innerHeight - rect.bottom;
    const spaceAbove = rect.top;
    const dropdownHeight = 320; // approximate max dropdown height
    setDropdownPosition(spaceBelow < dropdownHeight && spaceAbove > spaceBelow ? 'above' : 'below');
  };

  const openDropdown = () => {
    setIsOpen(true);
    setFilterText('');
    setHighlightedIndex(0);
    calculatePosition();
    requestAnimationFrame(() => filterInputRef?.focus());
  };

  const closeDropdown = () => {
    setIsOpen(false);
    setFilterText('');
  };

  // Get highlighted model name to preserve position across state changes
  const highlightedModelName = () => {
    const filtered = filteredModels();
    return filtered[highlightedIndex()]?.model;
  };

  // After a model change, restore highlighted index to same model name
  const restoreHighlight = (modelName: string | undefined) => {
    if (!modelName) return;
    const newIndex = filteredModels().findIndex(m => m.model === modelName);
    if (newIndex >= 0) setHighlightedIndex(newIndex);
  };

  // Keyboard handler for the dropdown
  const handleKeyDown = (e: KeyboardEvent) => {
    if (!isOpen()) return;

    const filtered = filteredModels();
    const len = Math.max(filtered.length, 1);

    switch (e.key) {
      case 'ArrowDown':
        e.preventDefault();
        setHighlightedIndex(i => (i + 1) % len);
        break;
      case 'ArrowUp':
        e.preventDefault();
        setHighlightedIndex(i => (i - 1 + len) % len);
        break;
      case 'ArrowRight': {
        e.preventDefault();
        const name = highlightedModelName();
        if (filtered[highlightedIndex()]) {
          incrementModelCount(filtered[highlightedIndex()]!);
          restoreHighlight(name);
        }
        break;
      }
      case 'ArrowLeft': {
        e.preventDefault();
        const name = highlightedModelName();
        if (filtered[highlightedIndex()]) {
          decrementModelCount(filtered[highlightedIndex()]!);
          restoreHighlight(name);
        }
        break;
      }
      case 'Enter': {
        e.preventDefault();
        const name = highlightedModelName();
        if (filtered[highlightedIndex()]) {
          const model = filtered[highlightedIndex()]!;
          if (model.count > 0) {
            resetModelCount(model);
          } else {
            incrementModelCount(model);
          }
          restoreHighlight(name);
        }
        break;
      }
      case 'Escape':
        e.preventDefault();
        closeDropdown();
        break;
    }
  };

  // Click outside to close
  createEffect(() => {
    if (!isOpen()) return;
    const handleClickOutside = (event: MouseEvent) => {
      if (!dropdownRef) return;
      if (!event.composedPath().includes(dropdownRef)) {
        closeDropdown();
      }
    };
    window.addEventListener('click', handleClickOutside);
    onCleanup(() => window.removeEventListener('click', handleClickOutside));
  });

  const compact = () => props.compact ?? false;

  return (
    <section
      ref={el => {
        dropdownRef = el;
      }}
      aria-label="Model selection"
      class={`relative ${compact() ? 'w-fit min-w-[320px]' : 'w-fit min-w-[380px]'}`}
      onKeyDown={handleKeyDown}
    >
      {/* Control area — consistent height, clickable to open */}
      <div
        ref={controlRef}
        class={`flex items-center gap-2 rounded-lg border bg-surface-card cursor-pointer min-h-[2rem] ${compact() ? 'px-2 py-0.5' : 'px-3 py-1'} ${isOpen() ? 'border-brand/50 ring-1 ring-brand/20' : 'border-white/[0.1] hover:border-white/[0.18]'}`}
        role="group"
        aria-label="Selected models"
        onClick={e => {
          if ((e.target as HTMLElement).closest('button')) return;
          if (!isOpen()) openDropdown();
        }}
      >
        <Icon aria-hidden="true" variant="models" as="div" wrapperSize={compact() ? 'sm' : 'md'} />
        <ul class="m-0 flex flex-1 list-none flex-wrap items-center gap-1 p-0">
          <Show
            when={hasSelectedModels()}
            fallback={
              <li
                class={`${compact() ? 'text-[10px]' : 'text-[14px]'} leading-normal font-medium text-muted`}
              >
                {props.placeholder ?? 'Agents'}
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
          aria-label={isOpen() ? 'Close' : 'Open model list'}
          aria-expanded={isOpen()}
          aria-haspopup="listbox"
          onClick={e => {
            e.stopPropagation();
            if (isOpen()) closeDropdown();
            else openDropdown();
          }}
          iconProps={{ 'aria-hidden': 'true' }}
          wrapperClass="ml-auto transition-transform duration-200"
          wrapperClassList={{ 'rotate-180': isOpen() }}
        />
      </div>

      {/* Dropdown — positioned dynamically above or below */}
      <Show when={isOpen()}>
        <ul
          class={`absolute left-0 right-0 z-50 list-none rounded-lg border border-default bg-surface-overlay p-0 shadow-lg shadow-black/30 max-h-[320px] overflow-y-auto ${dropdownPosition() === 'above' ? 'bottom-full mb-1' : 'top-full mt-1'}`}
          role="listbox"
        >
          {/* Filter input */}
          <li class="sticky top-0 z-10 p-2 bg-surface-overlay border-b border-default">
            <input
              ref={filterInputRef}
              type="text"
              value={filterText()}
              onInput={e => {
                setFilterText(e.currentTarget.value);
                setHighlightedIndex(0);
              }}
              placeholder="Type to filter..."
              class="w-full bg-surface-card border border-default rounded px-2 py-1 text-[12px] text-primary placeholder-muted outline-none focus:border-brand/50"
            />
          </li>

          {/* Model options */}
          <For each={filteredModels()}>
            {(model, index) => {
              const isHighlighted = () => index() === highlightedIndex();
              const isArena = isArenaMode(model.model);
              return (
                <li
                  role="option"
                  aria-selected={model.count > 0}
                  class={`flex items-center px-3 py-1.5 cursor-pointer transition-colors ${isHighlighted() ? 'bg-brand/10' : model.count > 0 ? 'bg-brand/5' : 'hover:bg-surface-hover'}`}
                  onMouseEnter={() => setHighlightedIndex(index())}
                  onClick={() => {
                    if (model.count > 0) resetModelCount(model);
                    else incrementModelCount(model);
                  }}
                >
                  {/* Counter group — visually grouped with tight spacing */}
                  <div class="flex items-center gap-0.5 flex-shrink-0 mr-3">
                    <button
                      type="button"
                      class="flex h-5 w-5 items-center justify-center rounded border border-default bg-surface-hover text-xs font-bold text-secondary hover:border-brand/50 hover:text-primary transition-colors cursor-pointer"
                      onClick={e => {
                        e.stopPropagation();
                        decrementModelCount(model);
                      }}
                    >
                      −
                    </button>
                    <span class="w-5 text-center text-xs font-medium text-brand">
                      {model.count}
                    </span>
                    <button
                      type="button"
                      class="flex h-5 w-5 items-center justify-center rounded border border-default bg-surface-hover text-xs font-bold text-secondary hover:border-brand/50 hover:text-primary transition-colors cursor-pointer"
                      onClick={e => {
                        e.stopPropagation();
                        incrementModelCount(model);
                      }}
                    >
                      +
                    </button>
                  </div>

                  {/* Agent/model name — left-aligned text for all items */}
                  <span
                    class={`text-[13px] font-medium flex-1 ${isArena ? 'text-yellow-400' : isHighlighted() ? 'text-primary' : 'text-secondary'}`}
                  >
                    {model.model.replace(/^⚔\s*/, '')}
                  </span>

                  {/* Arena indicator — at end of line for alignment */}
                  <Show when={isArena}>
                    <span class="text-[10px] text-yellow-500/70 ml-1">arena</span>
                  </Show>

                  {/* Selected indicator */}
                  <Show when={model.count > 0 && !isArena}>
                    <span class="text-xs text-brand ml-1">✓</span>
                  </Show>
                </li>
              );
            }}
          </For>

          {/* Empty state */}
          <Show when={filteredModels().length === 0}>
            <li class="px-3 py-4 text-center text-sm text-muted">No models match filter</li>
          </Show>
        </ul>
      </Show>
    </section>
  );
};
