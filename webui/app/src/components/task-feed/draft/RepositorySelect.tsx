/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal, createEffect, createMemo, onCleanup, For, Show } from 'solid-js';
import Fuse from 'fuse.js';
import type { DraftRepository } from './draftCardUtils';

type RepositorySelectProps = {
  items: DraftRepository[];
  selectedItem: DraftRepository | null;
  onSelect: (item: DraftRepository | null) => void;
  placeholder?: string;
  class?: string;
  testId?: string;
  id?: string;
};

export const RepositorySelect = (props: RepositorySelectProps) => {
  const [isOpen, setIsOpen] = createSignal(false);
  const [searchQuery, setSearchQuery] = createSignal('');
  let containerRef: HTMLDivElement | undefined;
  let inputRef: HTMLInputElement | undefined;

  // Create Fuse instance that updates when items change
  const fuseInstance = createMemo(() => {
    return new Fuse(props.items, {
      keys: ['name', 'keywords'],
      threshold: 0.3,
      includeScore: true,
    });
  });

  // Only set up click-outside handler when dropdown is open
  createEffect(() => {
    if (!isOpen()) return;

    const handleClickOutside = (event: MouseEvent) => {
      // Only close if dropdown is still open and click is actually outside
      if (!isOpen()) return;
      if (!containerRef) return;

      const target = event.target as Node;
      if (containerRef.contains(target)) return;

      setIsOpen(false);
      setSearchQuery('');
    };

    // Use a small timeout to avoid closing immediately after opening
    const timeoutId = setTimeout(() => {
      document.addEventListener('mousedown', handleClickOutside);
    }, 0);

    onCleanup(() => {
      clearTimeout(timeoutId);
      document.removeEventListener('mousedown', handleClickOutside);
    });
  });

  // Filter items based on search query
  const filteredItems = (): DraftRepository[] => {
    const query = searchQuery().trim();
    if (!query) {
      return props.items;
    }

    const instance = fuseInstance();
    const results = instance.search(query);
    return results.map(result => result.item);
  };

  const handleSelect = (item: DraftRepository) => {
    props.onSelect(item);
    setIsOpen(false);
    setSearchQuery('');
  };

  const selectedDisplayText = () => {
    if (props.selectedItem) {
      return props.selectedItem.name;
    }
    return props.placeholder || 'Select repository...';
  };

  const handleInputFocus = () => {
    setIsOpen(true);
  };

  const handleInputKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'Escape') {
      setIsOpen(false);
      setSearchQuery('');
      inputRef?.blur();
    }
  };

  return (
    <div class={`relative ${props.class || ''}`} ref={containerRef} data-testid={props.testId}>
      <div
        class="relative cursor-pointer"
        onClick={() => {
          setIsOpen(!isOpen());
          inputRef?.focus();
        }}
      >
        <input
          ref={inputRef}
          type="text"
          id={props.id}
          value={isOpen() ? searchQuery() : selectedDisplayText()}
          onInput={e => {
            setSearchQuery(e.currentTarget.value);
            setIsOpen(true);
          }}
          onFocus={handleInputFocus}
          onKeyDown={handleInputKeyDown}
          placeholder={props.placeholder || 'Select repository...'}
          class="w-full rounded-md border border-slate-200 px-3 py-1.5 text-sm focus:border-blue-500 focus:ring-2 focus:ring-blue-500 focus:outline-none"
          aria-label={props.placeholder || 'Repository'}
          aria-expanded={isOpen()}
          aria-haspopup="listbox"
        />
        <div class="pointer-events-none absolute inset-y-0 right-0 flex items-center pr-2">
          <svg
            class="h-4 w-4 text-slate-400"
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

      <Show when={isOpen()}>
        <div
          class="absolute z-50 mt-1 max-h-60 w-full overflow-auto rounded-md border border-slate-200 bg-white shadow-lg"
          role="listbox"
          onMouseDown={e => {
            // Prevent closing when clicking inside the dropdown
            e.stopPropagation();
          }}
        >
          <For each={filteredItems()}>
            {item => (
              <button
                type="button"
                role="option"
                aria-selected={props.selectedItem?.id === item.id}
                onClick={() => handleSelect(item)}
                class={`
                  w-full px-3 py-2 text-left text-sm hover:bg-blue-50
                  ${props.selectedItem?.id === item.id ? 'bg-blue-100 font-medium' : ''}
                `}
              >
                {item.name}
              </button>
            )}
          </For>
          <Show when={filteredItems().length === 0}>
            <div class="px-3 py-2 text-sm text-slate-500">No repositories found</div>
          </Show>
        </div>
      </Show>
    </div>
  );
};
