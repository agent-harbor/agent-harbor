/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { onMount, onCleanup, createEffect, createSignal, createUniqueId, For } from 'solid-js';
import TomSelect from 'tom-select';

type TomSelectProps<T = string> = {
  items: T[];
  selectedItem?: T | null;
  onSelect: (item: T | null) => void;
  getDisplayText: (item: T) => string;
  getKey: (item: T) => string;
  getSearchTokens?: (item: T) => string[];
  placeholder?: string;
  class?: string;
  testId?: string;
  id?: string;
};

export const TomSelectComponent = <T,>(props: TomSelectProps<T>) => {
  let selectRef: HTMLSelectElement | undefined;
  let toggleRef: HTMLButtonElement | undefined;
  let tomSelectInstance: TomSelect | undefined;
  const [dropdownReady, setDropdownReady] = createSignal(false);
  const generatedId = createUniqueId();
  let appliedItemsSignature: string | undefined;
  let appliedSelectedKey: string | undefined;
  // Draft cards historically reuse the select id across cards. The controlled
  // listbox still needs a document-unique id so aria-controls always resolves
  // to this component's popup rather than another card's popup.
  const dropdownId = `${props.id || 'tom-select'}-${generatedId}-listbox`;
  const normalize = (value: string) =>
    value
      .toLowerCase()
      .normalize('NFKD')
      .replace(/[^a-z0-9]/g, '');

  const isFuzzyMatch = (text: string, query: string) => {
    if (!query.length) return true;
    let index = 0;
    for (const char of text) {
      if (char === query[index]) {
        index += 1;
        if (index === query.length) {
          return true;
        }
      }
    }
    return false;
  };

  const syncItems = () => {
    if (!tomSelectInstance || typeof window === 'undefined') return;

    const itemOptions = props.items.map(item => {
      const displayText = props.getDisplayText(item);
      const tokens = props.getSearchTokens ? props.getSearchTokens(item) : [];
      return {
        item,
        displayText,
        key: props.getKey(item),
        searchTokens: tokens.map(token => token.toLowerCase()).join(' '),
      };
    });
    const signature = JSON.stringify(
      itemOptions.map(option => [option.key, option.displayText, option.searchTokens]),
    );

    // Opening the popup updates local accessibility state. Do not let that
    // lifecycle erase options already present in the TomSelect instance when
    // the logical input items have not changed.
    if (signature === appliedItemsSignature) return;
    appliedItemsSignature = signature;
    tomSelectInstance.clearOptions();

    itemOptions.forEach(({ displayText, item, key, searchTokens }) => {
      const normalizedText = normalize(displayText);
      tomSelectInstance!.addOption({
        value: key,
        text: displayText,
        normalizedText,
        searchTokens,
        item,
      });
    });

    tomSelectInstance.refreshOptions(false);
  };

  const syncSelectedItem = () => {
    if (!tomSelectInstance || typeof window === 'undefined') return;

    const newValue = props.selectedItem ? props.getKey(props.selectedItem) : '';
    // Parent draft reactivity may reconstruct props without changing the
    // logical selection. Reapplying that same selection would overwrite the
    // widget's current search/options while the user has it open.
    if (newValue === appliedSelectedKey) return;
    appliedSelectedKey = newValue;
    if (tomSelectInstance.getValue() !== newValue) {
      tomSelectInstance.setValue(newValue, true);
    }
  };

  onMount(() => {
    if (!selectRef || typeof window === 'undefined') return;

    tomSelectInstance = new TomSelect(selectRef, {
      create: false,
      maxItems: 1,
      openOnFocus: false,
      placeholder: props.placeholder || 'Select...',
      searchField: props.getSearchTokens ? ['text', 'searchTokens'] : ['text'],
      maxOptions: 100,
      score: (search: { query: string }) => {
        const query = normalize(search?.query ?? '');
        if (!query.length) {
          return () => 1;
        }
        return (option: Record<string, unknown>) => {
          const rawText = option['text'];
          const textValue = typeof rawText === 'string' ? rawText : '';
          const normalizedText = normalize(textValue);
          if (normalizedText.includes(query)) {
            return query.length / (normalizedText.length + 1);
          }
          const rawTokens = option['searchTokens'];
          const tokenValue = typeof rawTokens === 'string' ? rawTokens : '';
          const extraTokens = normalize(tokenValue);
          if (extraTokens.includes(query)) {
            return 0.8;
          }
          return isFuzzyMatch(normalizedText, query)
            ? query.length / (normalizedText.length + 5)
            : 0;
        };
      },
      onChange: (value: string) => {
        const option = tomSelectInstance?.options[value] as { item?: T } | undefined;
        const item = props.items.find(item => props.getKey(item) === value) ?? option?.item;
        props.onSelect(item || null);
      },
      onDropdownOpen: () => {
        toggleRef?.setAttribute('aria-expanded', 'true');
      },
      onDropdownClose: () => {
        toggleRef?.setAttribute('aria-expanded', 'false');
      },
    });
    tomSelectInstance.dropdown_content.id = dropdownId;
    // Synchronize the controlled options before mount completion. Waiting for
    // the first deferred effect leaves a window where a user/test can open and
    // populate the widget only to have that work cleared moments later.
    syncItems();

    // Ensure dropdown opacity and z-index for dark theme
    if (tomSelectInstance.dropdown) {
      tomSelectInstance.dropdown.style.backgroundColor = '#1f2937';
      tomSelectInstance.dropdown.style.border = '1px solid #374151';
      tomSelectInstance.dropdown.style.borderRadius = '0.5rem';
      tomSelectInstance.dropdown.style.boxShadow =
        '0 10px 15px -3px rgba(0, 0, 0, 0.5), 0 0 15px rgba(0, 255, 247, 0.05)';
      tomSelectInstance.dropdown.style.zIndex = '9999';
    }

    syncSelectedItem();

    // Ensure dropdown is closed after initialization
    tomSelectInstance.close();
    tomSelectInstance.blur();
    setDropdownReady(true);
  });

  createEffect(() => {
    syncItems();
  });

  createEffect(() => {
    syncSelectedItem();
  });

  onCleanup(() => {
    tomSelectInstance?.destroy();
  });

  // Derive an aria-label that exposes the currently selected value to
  // screen readers, falling back to the placeholder when nothing is
  // selected. TomSelect 2 puts role=combobox + aria-haspopup + the
  // dynamic aria-expanded on `focus_node` (the inner input it creates),
  // not on this outer wrapper. The wrapper is a layout container that
  // tests use as the data-testid anchor, so we surface the
  // user-meaningful state — selection text + keyboard hint — at that
  // level so SR users hitting the wrapper hear something useful even
  // before they descend into the combobox child.
  const ariaLabel = () => {
    const sel = props.selectedItem;
    const base = props.placeholder || 'Select';
    if (sel) {
      return `${base}: ${props.getDisplayText(sel)}`;
    }
    return base;
  };

  const toggleLabel = () => `Toggle ${props.placeholder || 'Select'} options`;
  const openDropdown = () => {
    if (!tomSelectInstance || tomSelectInstance.isDisabled) return;
    tomSelectInstance.open();
  };
  const closeDropdown = () => {
    tomSelectInstance?.close();
  };
  const toggleDropdown = () => {
    if (tomSelectInstance?.isOpen) {
      closeDropdown();
    } else {
      openDropdown();
    }
  };
  const handleToggleKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      openDropdown();
    } else if (event.key === 'Escape' && tomSelectInstance?.isOpen) {
      event.preventDefault();
      closeDropdown();
    } else if (event.key === 'Tab' && tomSelectInstance?.isOpen) {
      // Preserve normal focus traversal while ensuring the public toggle does
      // not leave an orphaned popup behind.
      closeDropdown();
    }
  };

  return (
    <div
      class={`${props.class ?? ''} relative`}
      data-testid={props.testId}
      aria-label={ariaLabel()}
      title="Type to filter, arrow keys to navigate, Enter to select, Esc to close"
    >
      <select ref={selectRef} id={props.id} class="tom-select-input" aria-label={props.placeholder}>
        <option value="">{props.placeholder || 'Select...'}</option>
        <For each={props.items}>
          {item => <option value={props.getKey(item)}>{props.getDisplayText(item)}</option>}
        </For>
      </select>
      <button
        ref={toggleRef}
        type="button"
        disabled={!dropdownReady()}
        aria-label={toggleLabel()}
        aria-expanded="false"
        aria-haspopup="listbox"
        aria-controls={dropdownId}
        class="absolute inset-y-0 right-0 z-10 w-8 cursor-pointer rounded-r-md bg-transparent text-transparent focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-brand disabled:cursor-default"
        title={toggleLabel()}
        onPointerDown={event => event.preventDefault()}
        onClick={toggleDropdown}
        onKeyDown={handleToggleKeyDown}
      >
        <span aria-hidden="true">▾</span>
      </button>
    </div>
  );
};
