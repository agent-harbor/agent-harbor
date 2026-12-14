/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The composer's text field: the one prompt input of every composer (the
 * instructions card on the new-conversation and task pages, the dashboard's
 * draft card), with the autocomplete menu and ghost text of its
 * `AutocompleteVM` (WAC-AREQ1) and the send keys (CARD-31, WHOME-AREQ10):
 * Enter sends, Shift+Enter is a new line, Ctrl+Enter / ⌘+Enter sends and
 * stays. Keys the field does not take go on to `onKeyDown`.
 *
 * Controlled: the composer owns the text (`value`) and hears every change,
 * typed or completed (`onValue`).
 */

import { Show, createEffect, createSignal, createUniqueId, onCleanup, type JSX } from 'solid-js';

import {
  completionOptionId,
  type AutocompleteState,
  type AutocompleteVM,
  type TextEdit,
} from '../../viewmodel/autocomplete-vm.js';
import { AutocompleteMenu, GhostText } from './AutocompleteMenu.js';
import { ComposerTextarea } from '../common/ComposerTextarea.js';

export interface ComposerFieldProps {
  value: string;
  /** The text changed: typed, or a completion accepted. */
  onValue: (value: string) => void;
  /** Enter (`stay` false) or Ctrl+Enter / ⌘+Enter (`stay` true). */
  onSend: (stay: boolean) => void;
  autocomplete?: AutocompleteVM | undefined;
  /** Keys the field did not take (not a completion key, not a send). */
  onKeyDown?: ((event: KeyboardEvent) => void) | undefined;
  onFocus?: (() => void) | undefined;
  ref?: ((element: HTMLTextAreaElement) => void) | undefined;
  placeholder?: string | undefined;
  disabled?: boolean | undefined;
  /**
   * In a scrolling host, the field's bottom edge stays put as it grows
   * (default true; `ComposerTextarea`). The dashboard's inline draft card
   * grows downwards, its controls staying under the text.
   */
  keepBottom?: boolean | undefined;
  /** The textarea's classes (its font, size, padding). */
  class: string;
  /** The ghost text's font classes: the textarea's, so the two line up. */
  ghostClass: string;
  testId?: string | undefined;
  /** The page offers Ctrl+Enter's send-and-stay (WHOME-AREQ10): the status bar says so. */
  sendAndStay?: boolean | undefined;
  ariaLabel: string;
  ariaInvalid?: boolean | undefined;
  ariaDescribedBy?: string | undefined;
}

export function ComposerField(props: ComposerFieldProps): JSX.Element {
  let textarea: HTMLTextAreaElement | undefined;

  // The VM is framework-free: its state is mirrored into a signal.
  const [ac, setAc] = createSignal<AutocompleteState | null>(null, { equals: false });
  const [caret, setCaret] = createSignal(0);
  const [scrollTop, setScrollTop] = createSignal(0);
  createEffect(() => {
    const vm = props.autocomplete;
    if (!vm) {
      setAc(null);
      return;
    }
    setAc(vm.state);
    const unsubscribe = vm.subscribe(() => setAc(vm.state));
    onCleanup(() => {
      unsubscribe();
      vm.close();
    });
  });

  const menuId = `composer-autocomplete-${createUniqueId()}`;
  const menuOpen = () => {
    const state = ac();
    return !!state && state.status !== 'closed';
  };
  /** The ghost shows only at a line's end, where no typed text sits under it. */
  const ghost = () => {
    const state = ac();
    if (!state?.ghost || state.status !== 'ready') return null;
    const next = props.value[caret()];
    return next === undefined || next === '\n' ? state.ghost : null;
  };

  /** Tells the VM where the caret is (input, click, caret keys). */
  const report = () => {
    if (!textarea) return;
    const at = textarea.selectionStart ?? textarea.value.length;
    setCaret(at);
    props.autocomplete?.update(textarea.value, at);
  };

  const applyEdit = (edit: TextEdit) => {
    setCaret(edit.caret);
    props.onValue(edit.text);
    if (textarea) {
      textarea.value = edit.text;
      textarea.setSelectionRange(edit.caret, edit.caret);
    }
  };

  const handleKeyDown = (event: KeyboardEvent) => {
    if (event.isComposing) return;
    const vm = props.autocomplete;
    if (vm) {
      const result = vm.keydown(event);
      if (result.handled) {
        event.preventDefault();
        if (result.edit) applyEdit(result.edit);
        return;
      }
    }
    if (event.key === 'Enter' && !event.shiftKey && !event.altKey) {
      event.preventDefault();
      vm?.close();
      if (props.value.trim()) vm?.remember(props.value.trim());
      props.onSend(event.ctrlKey || event.metaKey);
      return;
    }
    props.onKeyDown?.(event);
  };

  return (
    <div
      class="relative"
      data-composer-field
      data-send-and-stay={props.sendAndStay ? '' : undefined}
    >
      <Show when={menuOpen() && ac()}>
        {state => (
          <AutocompleteMenu
            state={state()}
            mode={props.autocomplete!.mode}
            id={menuId}
            onSelect={index => props.autocomplete?.select(index)}
            onAccept={index => {
              const edit = props.autocomplete?.accept(index);
              if (edit) applyEdit(edit);
              textarea?.focus();
            }}
          />
        )}
      </Show>
      <Show when={ghost()}>
        {g => (
          <GhostText
            text={props.value}
            caret={caret()}
            shared={g().shared}
            shortest={g().shortest}
            scrollTop={scrollTop()}
            class={props.ghostClass}
          />
        )}
      </Show>
      {/* Wraps and grows upwards, one line when empty (ds-composer-grow). */}
      <ComposerTextarea
        ref={element => {
          textarea = element;
          props.ref?.(element);
        }}
        value={props.value}
        onInput={event => {
          props.onValue(event.currentTarget.value);
          report();
        }}
        onFocus={() => {
          props.onFocus?.();
          void props.autocomplete?.prefetchHistory();
        }}
        onBlur={() => props.autocomplete?.close()}
        onKeyDown={handleKeyDown}
        // Caret moves re-evaluate the token under it (WebUI-PRD "Caret
        // movement re-evaluates completions").
        onKeyUp={event => {
          if (/^(Arrow|Home|End|Page)/.test(event.key)) report();
        }}
        onClick={() => report()}
        onScroll={event => setScrollTop(event.currentTarget.scrollTop)}
        placeholder={props.placeholder}
        // The prompt's own script decides its direction; the ghost text
        // (GhostText) mirrors the same text with the same rule.
        dir="auto"
        disabled={props.disabled}
        keepBottom={props.keepBottom}
        class={props.class}
        data-testid={props.testId}
        aria-label={props.ariaLabel}
        aria-invalid={props.ariaInvalid ? 'true' : undefined}
        aria-describedby={props.ariaDescribedBy}
        aria-autocomplete={props.autocomplete ? 'list' : undefined}
        aria-controls={menuOpen() && ac()?.status === 'ready' ? menuId : undefined}
        aria-activedescendant={
          menuOpen() && (ac()?.selected ?? -1) >= 0
            ? completionOptionId(menuId, ac()!.selected)
            : undefined
        }
      />
    </div>
  );
}

/** The composer's prose face, shared by the field and its ghost text. */
export const COMPOSER_PROSE =
  'font-manrope text-(length:--content-prose-size) leading-(--content-prose-line)';
