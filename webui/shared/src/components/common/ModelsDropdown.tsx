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
 *
 * The one agent picker: the dashboard's new-task card and the instructions
 * card both use it. A model is shown by its display name (`modelLabel`, the
 * one mapping every surface uses: "claude-opus-4-6" and "Claude opus 4 6" are
 * "Opus 4.6"), the value it stands for in its tooltip.
 */

import { createEffect, createMemo, createSignal, For, Show, onCleanup, untrack } from 'solid-js';

import { Icon } from './Icon/index.js';
import { closeLabel } from './Modal';
import { format, t } from '../../l10n';
import { modelLabel } from '../../lib/model-display-name.js';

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
  /**
   * The composer toolbar's picker (the instructions card, the dashboard
   * launcher): 28 px and a ghost — no edge of its own inside the composer's
   * frame, a hover fill, the brand ring while open.
   */
  compact?: boolean;
  /** Placeholder text when no models selected */
  placeholder?: string;
  /** The root's `data-testid`. */
  testId?: string;
}

// =============================================================================
// Helpers
// =============================================================================

const isArenaMode = (model: string) => model.startsWith('⚔');

/**
 * A model value as people say it: the arena mark dropped, then the display
 * name of the id it spells (a value may be an id, "claude-opus-4-6", or the
 * dashboard's "<Agent> <version words>", "Claude opus 4 6").
 */
export function modelChoiceLabel(model: string): string {
  const name = model.replace(/^⚔\s*/, '').trim();
  return modelLabel(name.replace(/\s+/g, '-')) || name;
}

// =============================================================================
// Sub-components
// =============================================================================

type ModelItemHandlers = {
  increment: (model: ModelEntry) => void;
  decrement: (model: ModelEntry) => void;
  reset: (model: ModelEntry) => void;
};

/** A chip's −, + and ×: a 24 px round target (WUI-HF-7) with a 12 px stroke glyph. */
const CHIP_BUTTON =
  'flex h-6 w-6 flex-none items-center justify-center rounded-full text-secondary transition-colors hover:bg-surface-hover hover:text-heading focus-ring cursor-pointer';

const ChipGlyph = (props: { d: string }) => (
  <svg
    class="h-3 w-3"
    viewBox="0 0 24 24"
    fill="none"
    stroke="currentColor"
    stroke-width="2.5"
    stroke-linecap="round"
    aria-hidden="true"
  >
    <path d={props.d} />
  </svg>
);

/** The accessible names of a model's − and +, shared by its chip and its list row. */
const fewerLabel = (name: string) =>
  format(t({ comment: 'name: an agent or model display name' })`Fewer ${name} agents`);
const moreLabel = (name: string) =>
  format(t({ comment: 'name: an agent or model display name' })`More ${name} agents`);

/**
 * A selected agent: [− count +] name [×] in one tonal chip, no edge: it sits
 * inside the picker's bordered field, where a second frame 2 px inside the
 * first only added a line (an arena pair in the warning hue).
 */
const ModelBadge = (props: { model: ModelEntry } & ModelItemHandlers) => {
  const isArena = () => isArenaMode(props.model.model);
  const name = () => modelChoiceLabel(props.model.model);
  const removeLabel = () => {
    const agent = name();
    return format(t({ comment: 'agent: an agent or model display name' })`Remove ${agent}`);
  };
  return (
    <li
      class={`flex h-6 flex-none items-center rounded-full border ${isArena() ? 'border-status-warning bg-status-warning/10' : 'border-transparent bg-surface-hover'}`}
    >
      <button
        type="button"
        class={CHIP_BUTTON}
        onClick={() => props.decrement(props.model)}
        aria-label={fewerLabel(name())}
        title={format(t({ ctx: 'fewer agents' })`Fewer`)}
      >
        <ChipGlyph d="M6 12h12" />
      </button>
      <span class="min-w-[1ch] text-center text-xs font-semibold tabular-nums text-heading">
        {props.model.count}
      </span>
      <button
        type="button"
        class={CHIP_BUTTON}
        onClick={() => props.increment(props.model)}
        aria-label={moreLabel(name())}
        title={format(t({ ctx: 'more agents' })`More`)}
      >
        <ChipGlyph d="M12 6v12M6 12h12" />
      </button>
      <span
        class={`whitespace-nowrap px-0.5 text-xs font-medium ${isArena() ? 'text-status-warning-text' : 'text-primary'}`}
        title={props.model.model.replace(/^⚔\s*/, '')}
      >
        {name()}
      </span>
      <button
        type="button"
        class={CHIP_BUTTON}
        onClick={() => props.reset(props.model)}
        aria-label={removeLabel()}
        title={format(t({ ctx: 'verb' })`Remove`)}
      >
        <ChipGlyph d="M7 7l10 10M17 7L7 17" />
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
  const [dropdownMaxHeight, setDropdownMaxHeight] = createSignal(320);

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

  // The parent's list and selection win when they change (a draft saved
  // elsewhere, the agents arriving after the first render).
  const entriesKey = (entries: ModelEntry[]) =>
    JSON.stringify(entries.map(entry => [entry.model, entry.count]));
  createEffect(() => {
    const next = buildModels();
    if (entriesKey(next) !== entriesKey(untrack(models))) setModels(next);
  });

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
    models().filter(m => {
      const text = filterText().toLowerCase();
      return (
        m.model.toLowerCase().includes(text) ||
        modelChoiceLabel(m.model).toLowerCase().includes(text)
      );
    }),
  );

  // Calculate dropdown position based on viewport space
  const calculatePosition = () => {
    if (!controlRef) return;
    const rect = controlRef.getBoundingClientRect();
    const spaceBelow = window.innerHeight - rect.bottom;
    const spaceAbove = rect.top;
    const dropdownHeight = 320; // the least room it opens into without flipping
    const side = spaceBelow < dropdownHeight && spaceAbove > spaceBelow ? 'above' : 'below';
    setDropdownPosition(side);
    // A completion list is at most 60 vh and stays 8 px inside the viewport (POP-8).
    const room = (side === 'above' ? spaceAbove : spaceBelow) - 12;
    setDropdownMaxHeight(Math.max(160, Math.min(window.innerHeight * 0.6, room)));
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
      aria-label={format(t`Model selection`)}
      data-testid={props.testId}
      class={`relative ${compact() ? 'w-fit min-w-[320px]' : 'w-fit min-w-[380px]'}`}
      onKeyDown={handleKeyDown}
    >
      {/* Control area — consistent height, clickable to open */}
      <div
        ref={controlRef}
        class={`flex items-center gap-2 border cursor-pointer ${
          compact()
            ? `min-h-7 rounded-md px-1.5 py-px ${isOpen() ? 'border-transparent bg-surface-hover ring-1 ring-brand-primary' : 'border-transparent hover:bg-surface-hover'}`
            : `min-h-8 rounded-lg bg-surface-input px-3 py-1 ${isOpen() ? 'border-brand-primary ring-1 ring-brand-primary/30' : 'border-bdr-interactive hover:border-[color-mix(in_oklab,var(--border-interactive)_60%,var(--text-primary))]'}`
        }`}
        role="group"
        aria-label={format(t`Selected models`)}
        onClick={e => {
          if ((e.target as HTMLElement).closest('button')) return;
          if (!isOpen()) openDropdown();
        }}
      >
        <Icon
          aria-hidden="true"
          variant="models"
          as="div"
          wrapperSize={compact() ? 'sm' : 'md'}
          wrapperClass="text-secondary"
        />
        <ul class="m-0 flex flex-1 list-none flex-wrap items-center gap-1 p-0">
          <Show
            when={hasSelectedModels()}
            fallback={
              <li
                class={`${compact() ? 'text-xs' : 'text-[14px]'} leading-normal font-medium text-muted`}
              >
                {props.placeholder ?? format(t`Agents`)}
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
          wrapperSize="md"
          size="sm"
          type="button"
          aria-label={isOpen() ? closeLabel() : format(t`Open model list`)}
          aria-expanded={isOpen()}
          aria-haspopup="listbox"
          onClick={e => {
            e.stopPropagation();
            if (isOpen()) closeDropdown();
            else openDropdown();
          }}
          iconProps={{ 'aria-hidden': 'true' }}
          wrapperClass="ms-auto transition-transform duration-base"
          wrapperClassList={{ 'rotate-180': isOpen() }}
        />
      </div>

      {/* Dropdown — positioned dynamically above or below */}
      <Show when={isOpen()}>
        <ul
          class={`absolute start-0 end-0 z-50 list-none popup-surface popup-list overflow-y-auto ${dropdownPosition() === 'above' ? 'bottom-full mb-1' : 'top-full mt-1'}`}
          style={{ 'max-height': `${dropdownMaxHeight()}px` }}
          role="listbox"
        >
          {/* Filter input */}
          <li class="sticky -top-1 z-10 -mx-1 -mt-1 mb-1 p-2 bg-surface-popup border-b border-bdr-subtle">
            <input
              ref={filterInputRef}
              type="text"
              value={filterText()}
              onInput={e => {
                setFilterText(e.currentTarget.value);
                setHighlightedIndex(0);
              }}
              placeholder={format(t`Type to filter...`)}
              class="w-full bg-surface-input border border-bdr-interactive rounded-md px-2 py-1 text-[13px] text-primary placeholder-muted outline-none focus:border-brand-primary"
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
                  class={`popup-item cursor-pointer ${model.count > 0 ? 'bg-brand/5' : ''}`}
                  data-highlighted={isHighlighted() ? '' : undefined}
                  onMouseEnter={() => setHighlightedIndex(index())}
                  onClick={() => {
                    if (model.count > 0) resetModelCount(model);
                    else incrementModelCount(model);
                  }}
                >
                  {/* Counter group — visually grouped with tight spacing */}
                  <div class="flex items-center gap-0.5 flex-shrink-0 me-3">
                    <button
                      type="button"
                      class="flex h-6 w-6 items-center justify-center rounded border border-bdr-interactive bg-surface-input text-xs font-bold text-secondary hover:border-brand-primary hover:text-heading transition-colors cursor-pointer"
                      onClick={e => {
                        e.stopPropagation();
                        decrementModelCount(model);
                      }}
                      aria-label={fewerLabel(modelChoiceLabel(model.model))}
                    >
                      −
                    </button>
                    <span class="w-5 text-center text-xs font-medium text-brand">
                      {model.count}
                    </span>
                    <button
                      type="button"
                      class="flex h-6 w-6 items-center justify-center rounded border border-bdr-interactive bg-surface-input text-xs font-bold text-secondary hover:border-brand-primary hover:text-heading transition-colors cursor-pointer"
                      onClick={e => {
                        e.stopPropagation();
                        incrementModelCount(model);
                      }}
                      aria-label={moreLabel(modelChoiceLabel(model.model))}
                    >
                      +
                    </button>
                  </div>

                  {/* Agent/model name — left aligned text for all items */}
                  <span
                    class={`font-medium flex-1 ${isArena ? 'text-status-warning-text' : 'text-primary'}`}
                    title={model.model.replace(/^⚔\s*/, '')}
                  >
                    {modelChoiceLabel(model.model)}
                  </span>

                  {/* Arena indicator — at end of line for alignment */}
                  <Show when={isArena}>
                    <span class="text-[11px] text-status-warning-text ms-1">
                      {format(t({ ctx: 'arena mode marker' })`arena`)}
                    </span>
                  </Show>

                  {/* Selected indicator */}
                  <Show when={model.count > 0 && !isArena}>
                    <span class="text-xs text-brand ms-1">✓</span>
                  </Show>
                </li>
              );
            }}
          </For>

          {/* Empty state */}
          <Show when={filteredModels().length === 0}>
            <li class="px-3 py-4 text-center text-sm text-muted">
              {format(t`No models match filter`)}
            </li>
          </Show>
        </ul>
      </Show>
    </section>
  );
};
