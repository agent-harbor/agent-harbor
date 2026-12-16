/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The status bar's shortcuts, and the one button every shortcut the bar shows
 * is drawn as (the operator, 2026-11-19: "All shortcuts displayed in the
 * statusbar should also act as buttons"). Each shortcut is a registry entry
 * (its keys, its label, its action and whether it applies); the key handler and
 * the button run the same entry's `run`, never a copy of it.
 *
 * Two groups (the operator, 2026-11-19: "important global shortcuts go to the
 * left, changing contextual shortcuts go to the right"): the global ones (the
 * inbox's Next, New conversation, All shortcuts) and the hints of the focused
 * element. A contextual hint acts on the element that has the focus: its action
 * is the key pressed there, and a hint that edits text (Shift+Enter) edits the
 * focused field and leaves the focus in it.
 */

import type { JSX } from 'solid-js';

import { barIconToneClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
import { format, t } from '@agent-harbor/webui-shared/l10n';

export interface StatusBarShortcut {
  /** Stable id (`data-shortcut`). */
  id: string;
  /** The keys as the bar shows them: ⌘N on macOS, Ctrl+N elsewhere. */
  keys: string;
  /** The `aria-keyshortcuts` value. */
  ariaKeys: string;
  /** What it does, as the bar shows it: already localized (a getter that formats it). */
  label: string;
  /** The action: what the key does. */
  run: () => void;
  /** Whether it applies now; a button that does not is disabled. Default: always. */
  enabled?: () => boolean;
  /** A hint about the focused element: clicking it leaves the focus where it is. */
  keepsFocus?: boolean;
}

/** A key as the hints send it to the focused element. */
export interface HintKey {
  key: string;
  code?: string;
  shiftKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
}

export const isTextField = (el: Element): el is HTMLTextAreaElement | HTMLInputElement =>
  el instanceof HTMLTextAreaElement ||
  (el instanceof HTMLInputElement && /^(text|search|url|email|tel|password)$/.test(el.type));

const FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"]), [contenteditable="true"]';

/** Inserts `text` at the caret of a text field, as typing it would (an `input` event follows). */
function insertIntoField(field: HTMLTextAreaElement | HTMLInputElement, text: string): void {
  const start = field.selectionStart ?? field.value.length;
  const end = field.selectionEnd ?? start;
  field.setRangeText(text, start, end, 'end');
  field.dispatchEvent(
    new InputEvent('input', { bubbles: true, inputType: 'insertLineBreak', data: text }),
  );
}

/** Moves the focus to the next (or previous) focusable element after `from`, as Tab does. */
function moveFocus(from: HTMLElement, backwards: boolean): void {
  const all = [...document.querySelectorAll<HTMLElement>(FOCUSABLE)].filter(
    el => !el.closest('[data-testid="app-footer"]') && el.getClientRects().length > 0,
  );
  const index = all.indexOf(from);
  const next = all[backwards ? index - 1 : index + 1];
  next?.focus();
}

/**
 * Presses `key` on `target`: the keydown the element's own handlers see, then,
 * when none of them took it, what the browser would have done (a synthetic
 * event does not type): Shift+Enter inserts a line break in a text field, Tab
 * moves the focus. The focus goes back to `target` first (a hint activated
 * from the keyboard has it).
 */
export function pressKey(target: HTMLElement, key: HintKey): void {
  if (document.activeElement !== target && target.isConnected)
    target.focus({ preventScroll: true });
  const event = new KeyboardEvent('keydown', {
    key: key.key,
    code: key.code ?? '',
    shiftKey: key.shiftKey ?? false,
    ctrlKey: key.ctrlKey ?? false,
    metaKey: key.metaKey ?? false,
    bubbles: true,
    cancelable: true,
  });
  if (!target.dispatchEvent(event)) return;
  if (key.key === 'Enter' && key.shiftKey) {
    if (isTextField(target)) insertIntoField(target, '\n');
    else if (target.isContentEditable) document.execCommand('insertLineBreak');
  } else if (key.key === 'Tab') {
    moveFocus(target, key.shiftKey ?? false);
  }
}

/** The status bar's text: the keys before the label, as every hint of the bar. */
export function ShortcutButton(props: {
  shortcut: StatusBarShortcut;
  /**
   * Its display classes (default `inline-flex`), e.g. `hidden md:inline-flex`
   * to drop it as the window narrows: on their own, since a `hidden` next to
   * the default `inline-flex` would not win in Tailwind 4's order.
   */
  display?: string;
  class?: string;
  testId?: string;
  ref?: (element: HTMLButtonElement) => void;
  /** Its panel is open: the button shows pressed. */
  on?: boolean;
}): JSX.Element {
  const enabled = () => props.shortcut.enabled?.() ?? true;
  const accessibleName = () => {
    const label = props.shortcut.label;
    const keys = props.shortcut.keys;
    return format(
      t({ comment: 'label: what the shortcut does; keys: its keys, e.g. ⌘N' })`${label} (${keys})`,
    );
  };
  return (
    <button
      type="button"
      ref={element => props.ref?.(element)}
      class={`group ${props.display ?? 'inline-flex'} h-5 flex-none items-center gap-1 whitespace-nowrap rounded-md px-1 text-xs leading-none ${barIconToneClass(props.on)} ${props.class ?? ''}`}
      aria-expanded={props.on}
      disabled={!enabled()}
      aria-label={accessibleName()}
      aria-keyshortcuts={props.shortcut.ariaKeys}
      data-shortcut={props.shortcut.id}
      data-testid={props.testId ?? `shortcut-${props.shortcut.id}`}
      // A hint about the focused element leaves the focus there (its text
      // field keeps the caret).
      onMouseDown={event => {
        if (props.shortcut.keepsFocus) event.preventDefault();
      }}
      onClick={() => props.shortcut.run()}
    >
      {/* One look on both sides of the bar: the key a key cap (the shared
          `.kbd`, as the search box's), never brighter than its label (the
          operator, 2026-11-21); both dim when the hint has nothing to do. */}
      <kbd class="kbd group-disabled:text-muted">{props.shortcut.keys}</kbd>
      <span class="font-manrope text-secondary group-enabled:group-hover:text-heading group-aria-expanded:text-heading group-disabled:text-muted">
        {props.shortcut.label}
      </span>
    </button>
  );
}
