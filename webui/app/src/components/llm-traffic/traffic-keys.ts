/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM view's keys (specs/LLM-Traffic-Visualizer.md LTV-AREQ6),
 * shared with the terminal view's: one table the view's key handler reads and
 * All shortcuts lists, so the two never disagree.
 */

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

export type TrafficKeyAction =
  | 'next'
  | 'previous'
  | 'next-in-thread'
  | 'previous-in-thread'
  | 'next-error'
  | 'previous-error'
  | 'focus-detail'
  | 'focus-list'
  | 'tab'
  | 'filter'
  | 'toggle-errors'
  | 'toggle-other'
  | 'cycle-thread'
  | 'follow'
  | 'gui'
  | 'tui'
  | 'copy'
  | 'row-menu'
  | 'maximize';

export interface TrafficKey {
  /** `KeyboardEvent.key` values. */
  keys: readonly string[];
  /** As All shortcuts shows them. */
  label: string;
  action: TrafficKeyAction;
  /** What the key does, in the current locale. */
  readonly help: string;
}

/**
 * One entry of the table. `help` is formatted on each read, so All shortcuts
 * (layout/Footer.tsx, which reads it as a string) shows it in the current
 * locale. The key labels are key names and stay as they are.
 */
function key(
  keys: readonly string[],
  label: string,
  action: TrafficKeyAction,
  help: Msg,
): TrafficKey {
  return {
    keys,
    label,
    action,
    get help() {
      return format(help);
    },
  };
}

export const TRAFFIC_KEYS: readonly TrafficKey[] = [
  key(['j', 'ArrowDown'], 'j / ↓', 'next', t`Next exchange`),
  key(['k', 'ArrowUp'], 'k / ↑', 'previous', t`Previous exchange`),
  key(['J'], 'J', 'next-in-thread', t`Next exchange of the thread`),
  key(['K'], 'K', 'previous-in-thread', t`Previous exchange of the thread`),
  key(['n'], 'n', 'next-error', t`Next error`),
  key(['N'], 'N', 'previous-error', t`Previous error`),
  key(['Enter'], 'Enter', 'focus-detail', t`Into the detail`),
  key(['Escape'], 'Esc', 'focus-list', t`Back to the list`),
  key(
    ['1', '2', '3', '4', '5', '6'],
    '1 – 6',
    'tab',
    t({
      comment: 'the detail tab names, in order',
    })`Turn, Conversation, Request, Response, Timing, Diff`,
  ),
  key(['/'], '/', 'filter', t({ ctx: 'verb' })`Filter`),
  // `!error` and `kind:other` are filter syntax: they stay as typed.
  key(['e'], 'e', 'toggle-errors', t`Errors only (!error)`),
  key(['a'], 'a', 'toggle-other', t`Non-inference traffic (kind:other)`),
  key(['t'], 't', 'cycle-thread', t`Cycle the thread filter`),
  key(['f'], 'f', 'follow', t`Follow the live session`),
  key(['g'], 'g', 'gui', t`This moment in the GUI`),
  key(['T'], 'T', 'tui', t`This moment in the TUI`),
  key(['c'], 'c', 'copy', t`Copy menu`),
  key(
    ['ContextMenu'],
    'Menu / ⇧F10',
    'row-menu',
    t`The exchange's menu: this moment in the GUI feed or the TUI`,
  ),
  key(['z'], 'z', 'maximize', t`Maximize the detail`),
];

/** The action of a key press, ignoring presses with Ctrl, Alt or Meta. */
export function trafficKeyAction(
  event: Pick<KeyboardEvent, 'key' | 'ctrlKey' | 'altKey' | 'metaKey'> & { shiftKey?: boolean },
): TrafficKey | undefined {
  if (event.ctrlKey || event.altKey || event.metaKey) return undefined;
  if (event.key === 'F10' && event.shiftKey)
    return TRAFFIC_KEYS.find(entry => entry.action === 'row-menu');
  return TRAFFIC_KEYS.find(entry => entry.keys.includes(event.key));
}
