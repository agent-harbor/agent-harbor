/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  onMount,
  onCleanup,
  createEffect,
  createMemo,
  createSignal,
  createUniqueId,
  For,
} from 'solid-js';
import TomSelect from 'tom-select';

import { format, t } from '../../l10n';

/** The placeholder of a select whose caller gives none. */
const selectPlaceholder = (): string => format(t`Select...`);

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
  let tomSelectInstance: TomSelect | undefined;
  const [dropdownOpen, setDropdownOpen] = createSignal(false);
  const [dropdownReady, setDropdownReady] = createSignal(false);
  const generatedId = createUniqueId();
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

  onMount(() => {
    if (!selectRef || typeof window === 'undefined') return;

    tomSelectInstance = new TomSelect(selectRef, {
      create: false,
      maxItems: 1,
      openOnFocus: false,
      placeholder: props.placeholder || selectPlaceholder(),
      searchField: props.getSearchTokens ? ['text', 'searchTokens'] : ['text'],
      maxOptions: 100,
      // TOM Select 2 hands the custom scorer the RAW QUERY STRING:
      // `search(query)` calls `settings.score.call(self, query)`, and its own
      // typings declare `score?: (query: string) => () => any`.
      //
      // This used to be typed (and read) as `{ query: string }`, so
      // `search.query` was always `undefined`, `query` normalized to `''`, and
      // the scorer returned the constant `() => 1` for every option. Sifter
      // keeps every option whose score is > 0, so NOTHING was ever filtered:
      // the dropdown showed the full list no matter what the user typed, and
      // the PRD's "Dropdown with fuzzy search using TOM Select"
      // (`specs/WebUI-PRD.md`, both the Repository and Branch selector
      // sections) did not actually work.
      //
      // A defensive object form is still accepted so a future TOM Select that
      // passes a prepared search object keeps working.
      score: (search: string | { query?: string }) => {
        const rawQuery = typeof search === 'string' ? search : (search?.query ?? '');
        const query = normalize(rawQuery);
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
        const item = props.items.find(item => props.getKey(item) === value);
        props.onSelect(item || null);
      },
      onDropdownOpen: () => {
        setDropdownOpen(true);
      },
      onDropdownClose: () => {
        setDropdownOpen(false);
      },
    });
    tomSelectInstance.dropdown_content.id = dropdownId;

    // The dropdown's surface, border and shadow are the popup surface's
    // (styles/tom-select.css); only its stacking is set here.
    if (tomSelectInstance.dropdown) {
      tomSelectInstance.dropdown.style.zIndex = '9999';
    }

    if (props.selectedItem) {
      tomSelectInstance.setValue(props.getKey(props.selectedItem), true);
    }

    // Ensure dropdown is closed after initialization
    tomSelectInstance.close();
    tomSelectInstance.blur();
    setDropdownReady(true);
  });

  /**
   * The option set, projected into the exact records TomSelect is fed.
   *
   * Derived through a `createMemo` on purpose. `props.items` is normally read
   * out of a parent memo that recomputes whenever ANY of its inputs change —
   * `DraftCardVM`, for instance, rebuilds every one of its view props when a
   * single draft field moves, so a keystroke in the prompt textarea or an
   * unrelated save-status transition re-published an identical option list.
   * Solid's default `===` comparison on the serialized projection below stops
   * those no-op republications from reaching the effect.
   *
   * That matters because rebuilding the option table is destructive: it drops
   * and re-adds every option, which rebuilds the dropdown DOM and discards the
   * user's in-progress filter. Doing that on unrelated state changes made a
   * dropdown close (or lose its typed query) while the user was still using it.
   */
  const optionRecords = createMemo(
    () =>
      props.items.map(item => {
        const displayText = props.getDisplayText(item);
        const tokens = props.getSearchTokens ? props.getSearchTokens(item) : [];
        return {
          value: props.getKey(item),
          text: displayText,
          normalizedText: normalize(displayText),
          searchTokens: tokens.map(token => token.toLowerCase()).join(' '),
        };
      }),
    undefined,
    {
      // Compare by content, not identity: a fresh array carrying the same
      // options must not count as a change.
      equals: (previous, next) =>
        previous.length === next.length &&
        previous.every((option, index) => {
          const candidate = next[index];
          return (
            candidate !== undefined &&
            option.value === candidate.value &&
            option.text === candidate.text &&
            option.searchTokens === candidate.searchTokens
          );
        }),
    },
  );

  createEffect(() => {
    const records = optionRecords();
    if (tomSelectInstance && typeof window !== 'undefined') {
      tomSelectInstance!.clearOptions();

      records.forEach(record => {
        tomSelectInstance!.addOption(record);
      });

      tomSelectInstance!.refreshOptions(false);
    }
  });

  createEffect(() => {
    if (tomSelectInstance && typeof window !== 'undefined') {
      const newValue = props.selectedItem ? props.getKey(props.selectedItem) : '';
      if (tomSelectInstance!.getValue() !== newValue) {
        tomSelectInstance!.setValue(newValue, true);
      }
    }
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
    const label = props.placeholder;
    if (sel) {
      const selection = props.getDisplayText(sel);
      return label
        ? format(
            t({
              comment:
                'label: what the select chooses (its placeholder); selection: the chosen item',
            })`${label}: ${selection}`,
          )
        : format(t({ comment: 'selection: the chosen item' })`Select: ${selection}`);
    }
    return label || format(t({ ctx: 'noun: a select control' })`Select`);
  };

  const toggleLabel = () => {
    const label = props.placeholder;
    return label
      ? format(
          t({
            comment: 'label: what the select chooses (its placeholder)',
          })`Toggle ${label} options`,
        )
      : format(t`Toggle Select options`);
  };
  const openDropdown = () => {
    if (!tomSelectInstance || tomSelectInstance.isDisabled) return;
    tomSelectInstance.open();
  };
  const closeDropdown = () => {
    tomSelectInstance?.close();
  };
  const toggleDropdown = () => {
    if (dropdownOpen()) {
      closeDropdown();
    } else {
      openDropdown();
    }
  };
  const handleToggleKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      openDropdown();
    } else if (event.key === 'Escape' && dropdownOpen()) {
      event.preventDefault();
      closeDropdown();
    } else if (event.key === 'Tab' && dropdownOpen()) {
      // Preserve the browser's normal focus traversal while ensuring a popup
      // opened from this separate public toggle does not remain orphaned.
      closeDropdown();
    }
  };

  return (
    <div
      class={`${props.class ?? ''} relative`}
      data-testid={props.testId}
      aria-label={ariaLabel()}
      title={format(t`Type to filter, arrow keys to navigate, Enter to select, Esc to close`)}
    >
      <select ref={selectRef} id={props.id} class="tom-select-input" aria-label={props.placeholder}>
        <option value="">{props.placeholder || selectPlaceholder()}</option>
        <For each={props.items}>
          {item => <option value={props.getKey(item)}>{props.getDisplayText(item)}</option>}
        </For>
      </select>
      <button
        type="button"
        disabled={!dropdownReady()}
        aria-label={toggleLabel()}
        aria-expanded={dropdownOpen()}
        aria-haspopup="listbox"
        aria-controls={dropdownId}
        class="absolute inset-y-0 end-0 z-10 w-8 cursor-pointer rounded-e-md bg-transparent text-transparent focus-ring disabled:cursor-default"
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
