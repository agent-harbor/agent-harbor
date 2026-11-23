/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The RAW LLM view's keys (specs/LLM-Traffic-Visualizer.md LTV-AREQ6),
 * shared with the terminal view's: one table the view's key handler reads and
 * All shortcuts lists, so the two never disagree.
 */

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
  help: string;
}

export const TRAFFIC_KEYS: readonly TrafficKey[] = [
  { keys: ['j', 'ArrowDown'], label: 'j / ↓', action: 'next', help: 'Next exchange' },
  { keys: ['k', 'ArrowUp'], label: 'k / ↑', action: 'previous', help: 'Previous exchange' },
  { keys: ['J'], label: 'J', action: 'next-in-thread', help: 'Next exchange of the thread' },
  {
    keys: ['K'],
    label: 'K',
    action: 'previous-in-thread',
    help: 'Previous exchange of the thread',
  },
  { keys: ['n'], label: 'n', action: 'next-error', help: 'Next error' },
  { keys: ['N'], label: 'N', action: 'previous-error', help: 'Previous error' },
  { keys: ['Enter'], label: 'Enter', action: 'focus-detail', help: 'Into the detail' },
  { keys: ['Escape'], label: 'Esc', action: 'focus-list', help: 'Back to the list' },
  {
    keys: ['1', '2', '3', '4', '5', '6'],
    label: '1 – 6',
    action: 'tab',
    help: 'Turn, Conversation, Request, Response, Timing, Diff',
  },
  { keys: ['/'], label: '/', action: 'filter', help: 'Filter' },
  { keys: ['e'], label: 'e', action: 'toggle-errors', help: 'Errors only (!error)' },
  { keys: ['a'], label: 'a', action: 'toggle-other', help: 'Non-inference traffic (kind:other)' },
  { keys: ['t'], label: 't', action: 'cycle-thread', help: 'Cycle the thread filter' },
  { keys: ['f'], label: 'f', action: 'follow', help: 'Follow the live session' },
  { keys: ['g'], label: 'g', action: 'gui', help: 'This moment in the GUI' },
  { keys: ['T'], label: 'T', action: 'tui', help: 'This moment in the TUI' },
  { keys: ['c'], label: 'c', action: 'copy', help: 'Copy menu' },
  {
    keys: ['ContextMenu'],
    label: 'Menu / ⇧F10',
    action: 'row-menu',
    help: "The exchange's menu: this moment in the GUI feed or the TUI",
  },
  { keys: ['z'], label: 'z', action: 'maximize', help: 'Maximize the detail' },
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
