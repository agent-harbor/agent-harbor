/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createEffect, createMemo, createSignal, For, Show, onCleanup } from 'solid-js';
import Fuse from 'fuse.js';

import { Icon } from './Icon';

export type AgentSelection = {
  model: string;
  instances: number;
};

type Model = {
  count: number;
  model: string;
};

type ModelsDropdownProps = {
  availableModels: string[];
  selectedModels: AgentSelection[];
  onSelectionChange: (selections: AgentSelection[]) => void;
  placeholder?: string;
  testId?: string;
  class?: string;
};

type ModelItemHandlers = {
  increment: (model: Model) => void;
  decrement: (model: Model) => void;
  reset: (model: Model) => void;
};

type ModelItemProps = {
  model: Model;
} & ModelItemHandlers;

type CountButtonProps = {
  model: Model;
  size: 'sm' | 'md';
} & Pick<ModelItemHandlers, 'increment' | 'decrement'>;

const MAX_INSTANCES = 10;

// TODO: Use @apply directive
const countIconClass = 'bg-white border border-[#E2E8F0] rounded-[110px] cursor-pointer';

const CountButtons = (props: CountButtonProps) => (
  <>
    <Icon
      as="button"
      variant="minus"
      wrapperSize={props.size}
      type="button"
      aria-label="Decrease model count"
      iconProps={{ 'aria-hidden': 'true' }}
      onClick={() => props.decrement(props.model)}
      wrapperClass={`${countIconClass} ${props.size === 'sm' ? 'p-1' : 'p-2'}`}
    />
    <output
      aria-label={`${props.model.count} selected count`}
      aria-live="polite"
      class={`
        font-manrope text-[12px] leading-normal font-medium text-[#004DFF]
      `}
    >
      {props.model.count}
    </output>
    <Icon
      as="button"
      variant="plus"
      wrapperSize={props.size}
      type="button"
      aria-label="Increase model count"
      iconProps={{ 'aria-hidden': 'true' }}
      onClick={() => props.increment(props.model)}
      wrapperClass={`${countIconClass} ${props.size === 'sm' ? 'p-1' : 'p-2'}`}
    />
  </>
);

const ModelBadge = (props: ModelItemProps) => (
  <li
    class={`
      flex items-center gap-1 rounded-[100px] border border-[#E2E8F0]
      bg-[#F5F6F9] p-1
    `}
  >
    <CountButtons
      model={props.model}
      size="sm"
      increment={props.increment}
      decrement={props.decrement}
    />
    <span
      class={`
        text-[12px] leading-normal font-semibold tracking-[-0.24px]
        text-[#4A5868]
      `}
    >
      {props.model.model}
    </span>
    <Icon
      as="button"
      variant="close"
      wrapperSize="sm"
      type="button"
      aria-label="Reset model count"
      iconProps={{ 'aria-hidden': 'true' }}
      onClick={() => props.reset(props.model)}
      wrapperClass="cursor-pointer rounded-[100px] border border-[#FA6060]"
    />
  </li>
);

const ModelOption = (props: ModelItemProps) => (
  <li
    role="option"
    aria-selected={props.model.count > 0}
    class={`
      group flex items-center gap-2 bg-white p-2
      first:rounded-t-lg
      last:rounded-b-lg
      hover:bg-[#F5F6F9]
    `}
  >
    <CountButtons
      model={props.model}
      size="md"
      increment={props.increment}
      decrement={props.decrement}
    />
    <span
      class={`
        text-[14px] leading-normal font-medium text-[#4B5563CC]
        group-hover:font-bold group-hover:text-[#4A5868]
      `}
    >
      {props.model.model}
    </span>
  </li>
);

export const ModelsDropdown = (props: ModelsDropdownProps) => {
  const [isOpen, setIsOpen] = createSignal(false);
  const [searchQuery, setSearchQuery] = createSignal('');
  const [models, setModels] = createSignal<Model[]>([]);
  let dropdownRef: Element;
  let searchInputRef: HTMLInputElement | undefined;

  // Convert AgentSelection[] to Model[]
  const selectionsToModels = (selections: AgentSelection[], available: string[]): Model[] => {
    const selectionMap = new Map<string, number>();
    for (const selection of selections) {
      selectionMap.set(selection.model, selection.instances);
    }
    return available.map(modelName => ({
      model: modelName,
      count: selectionMap.get(modelName) || 0,
    }));
  };

  // Convert Model[] to AgentSelection[]
  const modelsToSelections = (models: Model[]): AgentSelection[] => {
    return models.filter(m => m.count > 0).map(m => ({ model: m.model, instances: m.count }));
  };

  // Initialize models from props on mount and when props change
  createEffect(() => {
    const available = props.availableModels ?? [];
    const selected = props.selectedModels ?? [];
    const currentModels = selectionsToModels(selected, available);
    setModels(currentModels);
  });

  // Create Fuse instance that updates when models change
  const fuseInstance = createMemo(() => {
    const currentModels = models();
    return new Fuse(currentModels, {
      keys: ['model'],
      threshold: 0.3,
      includeScore: true,
    });
  });

  const updateModel = (name: string, updater: (count: number) => number) => {
    const currentModels = models();
    const updated = currentModels.map(m =>
      m.model === name
        ? { ...m, count: Math.max(0, Math.min(MAX_INSTANCES, updater(m.count))) }
        : m,
    );

    // Update internal state immediately to prevent resets
    setModels(updated);

    // Notify parent of changes - let parent control the state
    const selections = modelsToSelections(updated);
    props.onSelectionChange(selections);
  };
  const incrementModelCount = (model: Model) => updateModel(model.model, c => c + 1);
  const decrementModelCount = (model: Model) => updateModel(model.model, c => c - 1);
  const resetModelCount = (model: Model) => updateModel(model.model, () => 0);

  const selectedModels = createMemo(() => models().filter(model => model.count > 0));
  const hasSelectedModels = createMemo(() => selectedModels().length > 0);

  // Filter models based on search query
  const filteredModels = createMemo(() => {
    const query = searchQuery().trim();
    if (!query) {
      return models();
    }

    const instance = fuseInstance();
    const results = instance.search(query);
    return results.map(result => result.item);
  });

  const toggleDropdown = () => {
    setIsOpen(prev => {
      const newValue = !prev;
      if (newValue && searchInputRef) {
        // Focus search input when opening
        setTimeout(() => searchInputRef?.focus(), 0);
      } else {
        // Clear search when closing
        setSearchQuery('');
      }
      return newValue;
    });
  };

  createEffect(() => {
    if (!isOpen()) return;

    const handleClickOutside = (event: MouseEvent) => {
      // Only close if dropdown is still open and click is actually outside
      if (!isOpen()) return;
      if (!dropdownRef) return;

      const path = event.composedPath();
      if (path.includes(dropdownRef)) return;

      setIsOpen(false);
      setSearchQuery('');
    };

    // Use a small timeout to avoid closing immediately after opening
    const timeoutId = setTimeout(() => {
      window.addEventListener('click', handleClickOutside);
    }, 0);

    onCleanup(() => {
      clearTimeout(timeoutId);
      window.removeEventListener('click', handleClickOutside);
    });
  });

  const containerClass = () => (props.class ? `relative ${props.class}` : 'relative');

  return (
    <section
      ref={el => {
        dropdownRef = el;
      }}
      aria-label="Model selection"
      class={containerClass()}
      data-testid={props.testId}
    >
      <div
        classList={{
          'items-start': hasSelectedModels(),
          'items-center': !hasSelectedModels(),
        }}
        class="flex gap-2 rounded-lg border border-[#D4DAE3] bg-white px-3 py-1"
        role="group"
        aria-label="Selected models"
      >
        <Icon aria-hidden="true" variant="models" as="div" wrapperSize="md" />
        <ul
          class="m-0 flex flex-1 list-none flex-wrap items-center gap-1 p-0"
          aria-label="Selected models"
        >
          <Show
            when={hasSelectedModels()}
            fallback={
              <li
                class={`
                  text-[14px] leading-normal font-medium tracking-[-0.14px]
                  text-[#4A5868]
                `}
                aria-hidden="true"
              >
                {props.placeholder || 'Model'}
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
          type="button"
          aria-label={isOpen() ? 'Hide model list' : 'Show model list'}
          aria-expanded={isOpen()}
          aria-haspopup="listbox"
          onClick={toggleDropdown}
          iconProps={{ 'aria-hidden': 'true' }}
          wrapperClass="ml-auto transition-transform duration-200"
          wrapperClassList={{
            'rotate-180': isOpen(),
          }}
        />
      </div>
      <Show when={isOpen()}>
        <div
          class={`
            absolute right-0 left-0 z-10 mt-1 rounded-lg border
            border-[#D4DAE3] bg-white
          `}
          onMouseDown={e => {
            // Prevent closing when clicking inside the dropdown
            e.stopPropagation();
          }}
        >
          <div class="border-b border-[#D4DAE3] p-2">
            <input
              ref={searchInputRef}
              type="text"
              value={searchQuery()}
              onInput={e => setSearchQuery(e.currentTarget.value)}
              placeholder="Search models..."
              class="w-full rounded-md border border-[#D4DAE3] px-3 py-1.5 text-[14px] focus:border-[#004DFF] focus:outline-none focus:ring-2 focus:ring-[#004DFF]"
              aria-label="Search models"
            />
          </div>
          <ul class="list-none p-0" aria-label="Available models" role="listbox">
            <For
              each={filteredModels()}
              fallback={
                <li
                  class={`
                    p-2 text-[14px] leading-normal font-medium tracking-[-0.14px]
                    text-[#4A5868]
                  `}
                >
                  No models found
                </li>
              }
            >
              {model => (
                <ModelOption
                  model={model}
                  increment={incrementModelCount}
                  decrement={decrementModelCount}
                  reset={resetModelCount}
                />
              )}
            </For>
          </ul>
        </div>
      </Show>
    </section>
  );
};
