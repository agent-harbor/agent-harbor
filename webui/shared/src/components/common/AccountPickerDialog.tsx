/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AccountPickerDialog -- the web account picker (WPAR-AREQ4 of
 * specs/WebUI-PRD.md; ACCP-AREQ1 of specs/Credentials-Management.md).
 *
 * A pure renderer of {@link AccountPickerVM}: a filter box at the top that has
 * focus when the dialog opens, then the rows the endpoint answered, an Auto
 * entry per strategy first, then every account. All behaviour (filter,
 * highlight, which rows can be chosen) is the ViewModel's; this component
 * draws it and forwards keys and clicks.
 *
 * Accessibility: the dialog is a modal `dialog`; the filter box is a `combobox`
 * that owns the highlight through `aria-activedescendant`, the rows are the
 * `option`s of a `listbox`, and a disabled row is `aria-disabled` and carries
 * its reason in its accessible description, so a screen reader reads why it
 * cannot be chosen. The highlighted row's reason is also in a live hint line.
 *
 * With a confirm step (TPK-AREQ5; the account popup's Switch Account) choosing a
 * row shows the row's name, the instance's text and the two actions **Confirm**
 * and **Back** in place of the list; the list and the filter stay in the
 * document, hidden, so Back returns to them as they were. The focus is on
 * Confirm, `Enter` confirms, `Esc` is Back, Tab moves between the two actions.
 */

import { For, Show, createEffect, createSignal, onCleanup, onMount } from 'solid-js';

import type { AccountPickerRow, AccountPickerVM } from '../../viewmodel/account-picker-vm.js';

export interface AccountPickerDialogProps {
  /** The picker's state; the parent creates it and feeds it the endpoint's answer. */
  vm: AccountPickerVM;
}

/** The parts of `title`, each flagged when the filter matched it (highlighted). */
export function titleParts(
  title: string,
  matchedIndices: readonly number[],
): Array<{ text: string; matched: boolean }> {
  const matched = new Set(matchedIndices);
  const parts: Array<{ text: string; matched: boolean }> = [];
  [...title].forEach((char, index) => {
    const isMatched = matched.has(index);
    const last = parts[parts.length - 1];
    if (last && last.matched === isMatched) {
      last.text += char;
    } else {
      parts.push({ text: char, matched: isMatched });
    }
  });
  return parts;
}

let dialogCounter = 0;

export function AccountPickerDialog(props: AccountPickerDialogProps) {
  const id = `account-picker-${++dialogCounter}`;
  const listId = `${id}-list`;
  const optionId = (row: AccountPickerRow) => `${id}-option-${row.id}`;
  const reasonId = (row: AccountPickerRow) => `${id}-reason-${row.id}`;

  // The ViewModel is framework-free; a version signal makes the view re-read it.
  const [version, setVersion] = createSignal(0);
  const unsubscribe = props.vm.subscribe(() => setVersion(v => v + 1));
  onCleanup(unsubscribe);
  const read = <T,>(value: () => T): T => {
    version();
    return value();
  };

  let filterRef: HTMLInputElement | undefined;
  let listRef: HTMLUListElement | undefined;

  // The filter box has focus when the dialog opens (TPK-AREQ2).
  onMount(() => {
    filterRef?.focus();
  });

  // The ViewModel decides where keys go; keep the DOM focus in step with it.
  createEffect(() => {
    const focus = read(() => props.vm.focus);
    if (typeof document === 'undefined') return;
    const target = focus === 'list' ? listRef : filterRef;
    if (target && document.activeElement !== target) target.focus();
  });

  // Keep the highlighted row in view as the keys move it.
  createEffect(() => {
    const row = read(() => props.vm.highlightedRow);
    if (!row || typeof document === 'undefined') return;
    document.getElementById(optionId(row))?.scrollIntoView?.({ block: 'nearest' });
  });

  // The confirm step: the focus goes to Confirm when it shows, and back to the list or the
  // filter (where the VM keeps it) when Back returns to them.
  let confirmRef: HTMLButtonElement | undefined;
  let backRef: HTMLButtonElement | undefined;
  createEffect(() => {
    const confirming = read(() => props.vm.confirming !== null);
    if (typeof document === 'undefined') return;
    queueMicrotask(() => {
      const target = confirming ? confirmRef : props.vm.focus === 'list' ? listRef : filterRef;
      target?.focus();
    });
  });

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.isComposing) return;
    if (props.vm.confirming) {
      // Two actions: Tab stays between them, and Enter on Back is Back (the button's own click).
      if (event.key === 'Tab') {
        event.preventDefault();
        event.stopPropagation();
        (document.activeElement === confirmRef ? backRef : confirmRef)?.focus();
        return;
      }
      if (event.key === 'Enter' && event.target === backRef) return;
    }
    if (props.vm.handleKey(event)) {
      event.preventDefault();
      // The dialog may sit inside another modal: a key it took is not the parent's.
      event.stopPropagation();
    }
  };

  return (
    <div
      class="fixed inset-0 z-[60] flex items-center justify-center bg-black/60"
      data-testid="account-picker-backdrop"
      onClick={event => {
        // The dialog may sit over another modal: a click on its backdrop is not
        // a click on that modal's backdrop.
        event.stopPropagation();
        props.vm.dismiss();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label={`Choose an account for ${props.vm.agent}`}
        data-testid="account-picker"
        class="popup-surface w-full max-w-lg rounded-xl"
        onClick={event => event.stopPropagation()}
        onKeyDown={onKeyDown}
      >
        <div class="border-b border-bdr px-4 py-3">
          <div class="mb-2 text-xs font-bold uppercase tracking-wide text-secondary">
            Account · {props.vm.agent}
          </div>
          <input
            ref={filterRef}
            type="text"
            role="combobox"
            aria-label="Filter accounts"
            aria-expanded="true"
            aria-autocomplete="list"
            aria-controls={listId}
            aria-activedescendant={read(() => {
              const row = props.vm.highlightedRow;
              return row ? optionId(row) : undefined;
            })}
            data-testid="account-picker-filter"
            autocomplete="off"
            spellcheck={false}
            placeholder="Type to search accounts..."
            value={read(() => props.vm.filter)}
            onInput={event => props.vm.setFilter(event.currentTarget.value)}
            onFocus={() => props.vm.setFocus('filter')}
            class="w-full rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm text-primary placeholder-muted focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
            classList={{ hidden: read(() => props.vm.confirming !== null) }}
          />
        </div>

        <Show when={read(() => props.vm.status) === 'loading'}>
          <div
            role="status"
            class="px-4 py-6 text-sm text-muted"
            data-testid="account-picker-loading"
          >
            Loading accounts...
          </div>
        </Show>
        <Show when={read(() => props.vm.status) === 'error'}>
          <div
            role="alert"
            class="px-4 py-6 text-sm text-red-400"
            data-testid="account-picker-error"
          >
            {read(() => props.vm.error)}
          </div>
        </Show>
        <Show when={read(() => props.vm.isEmpty)}>
          <div class="px-4 py-6 text-sm text-muted" data-testid="account-picker-empty">
            No accounts.
          </div>
        </Show>
        <Show when={read(() => props.vm.hasNoMatch)}>
          <div class="px-4 py-6 text-sm text-muted" data-testid="account-picker-no-match">
            No matching account.
          </div>
        </Show>

        <ul
          ref={listRef}
          id={listId}
          role="listbox"
          aria-label="Accounts"
          tabindex="-1"
          data-testid="account-picker-list"
          onFocus={() => props.vm.setFocus('list')}
          class="max-h-72 overflow-y-auto py-1 focus:outline-none"
          classList={{
            hidden:
              read(() => props.vm.rows.length) === 0 || read(() => props.vm.confirming !== null),
          }}
        >
          <For each={read(() => [...props.vm.rows])}>
            {(row, index) => (
              <li
                id={optionId(row)}
                role="option"
                data-testid="account-picker-option"
                data-option-id={row.id}
                aria-selected={read(() => props.vm.highlightedIndex === index())}
                aria-disabled={row.disabled ? 'true' : undefined}
                aria-describedby={row.disabled ? reasonId(row) : undefined}
                onClick={() => props.vm.click(index())}
                class="flex cursor-pointer flex-wrap items-baseline gap-x-2 px-4 py-1.5 text-sm"
                classList={{
                  'bg-brand/15': read(() => props.vm.highlightedIndex === index()),
                  'text-primary': !row.disabled,
                  'text-muted cursor-not-allowed': !!row.disabled,
                }}
              >
                <span class="font-medium">
                  <For each={titleParts(row.title, row.matchedIndices)}>
                    {part => (
                      <Show when={part.matched} fallback={<>{part.text}</>}>
                        <mark class="bg-transparent font-bold text-brand">{part.text}</mark>
                      </Show>
                    )}
                  </For>
                </span>
                <Show when={row.details.length > 0}>
                  <span class="text-xs text-muted">{row.details.join(' · ')}</span>
                </Show>
                <Show when={row.disabled}>
                  <span id={reasonId(row)} class="text-xs text-amber-400">
                    {row.disabled!.message}
                  </span>
                </Show>
              </li>
            )}
          </For>
        </ul>

        {/* The confirm step (TPK-AREQ5): the chosen row, the instance's text, Confirm and Back. */}
        <Show when={read(() => props.vm.confirming)}>
          {confirmation => (
            <div
              role="group"
              aria-label="Confirm the choice"
              data-testid="account-picker-confirm"
              class="px-4 py-3 text-sm"
            >
              <div class="font-medium text-primary" data-testid="account-picker-confirm-item">
                {confirmation().row.title}
              </div>
              <For each={confirmation().lines}>
                {line => (
                  <p class="mt-1 text-secondary" data-testid="account-picker-confirm-line">
                    {line}
                  </p>
                )}
              </For>
              <div class="mt-3 flex gap-2">
                <button
                  type="button"
                  ref={confirmRef}
                  data-testid="account-picker-confirm-accept"
                  class="rounded border border-brand/60 bg-brand/15 px-3 py-1 text-primary hover:bg-brand/25 focus:outline-none focus:ring-1 focus:ring-brand"
                  onClick={() => props.vm.confirm()}
                >
                  Confirm
                </button>
                <button
                  type="button"
                  ref={backRef}
                  data-testid="account-picker-confirm-back"
                  class="rounded border border-bdr px-3 py-1 text-secondary hover:text-primary focus:outline-none focus:ring-1 focus:ring-brand"
                  onClick={() => props.vm.back()}
                >
                  Back
                </button>
              </div>
            </div>
          )}
        </Show>

        <Show when={read(() => props.vm.confirming === null)}>
          <div
            class="min-h-[2rem] border-t border-bdr px-4 py-2 text-xs text-muted"
            aria-live="polite"
            data-testid="account-picker-hint"
          >
            {read(() => props.vm.hint)}
          </div>
          <div class="border-t border-bdr px-4 py-2 text-xs text-muted">
            <kbd class="font-bold text-secondary">↑↓</kbd> Move
            <span class="mx-2">•</span>
            <kbd class="font-bold text-secondary">Enter</kbd> Choose
            <span class="mx-2">•</span>
            <kbd class="font-bold text-secondary">Tab</kbd> Filter / list
            <span class="mx-2">•</span>
            <kbd class="font-bold text-secondary">Esc</kbd> Close
          </div>
        </Show>
      </div>
    </div>
  );
}
