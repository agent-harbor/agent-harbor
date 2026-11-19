/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskHealthChips component (Session-Analytics M4).
 *
 * Renders the two session-health chips on the Task Details header:
 * - **⛨ N halts prevented** — deep-links to the Session Analytics session view.
 * - **◳ N changes recorded · S MB** — opens the AgentHarborFS Snapshot Browser.
 *
 * Pure view: all counts/labels/deep-link intents come from the
 * `task-health-chips-vm` ViewModel; this component maps semantic state to
 * glyphs + styling and forwards activation as a navigation intent.
 */

import { Show } from 'solid-js';

import type {
  TaskHealthChips as TaskHealthChipsVM,
  HealthChipNavIntent,
} from '../../viewmodel/task-health-chips-vm.js';

const CHIP_GLYPH = {
  'halts-prevented': '⛨', // ⛨
  'changes-recorded': '◳', // ◳
} as const;

export interface TaskHealthChipsProps {
  /** The derived chips from `deriveTaskHealthChips`. */
  chips: TaskHealthChipsVM;
  /** Called when a chip is activated, with its deep-link navigation intent. */
  onActivate: (intent: HealthChipNavIntent) => void;
  /**
   * Show a chip only when its count is above zero (the status bar shows the
   * halts prevented and the snapshots recorded only when relevant).
   */
  hideEmpty?: boolean;
  /**
   * Only one of the chips: the instructions card's centre group shows the
   * halts prevented, the status bar the snapshots (the operator, 2026-11-19).
   */
  only?: 'halts' | 'changes';
}

export const TaskHealthChips = (props: TaskHealthChipsProps) => {
  const chipClass =
    'inline-flex min-w-0 items-center gap-1 rounded-full border border-bdr-subtle bg-surface-hover px-2 py-0.5 text-xs text-secondary transition-colors hover:border-brand-primary/50 hover:text-heading focus:outline-none focus:ring-1 focus:ring-brand-primary';

  return (
    <div
      class="flex min-w-0 flex-shrink-0 flex-wrap items-center gap-1 sm:gap-2"
      data-testid="task-health-chips"
    >
      <Show
        when={
          props.only !== 'changes' && (!props.hideEmpty || props.chips.haltsPrevented.count > 0)
        }
      >
        <button
          type="button"
          class={chipClass}
          data-testid={props.chips.haltsPrevented.testId}
          data-nav-target={props.chips.haltsPrevented.nav.target}
          data-nav-route={props.chips.haltsPrevented.nav.route}
          title="View prevented halts in Session Analytics"
          aria-label={props.chips.haltsPrevented.label}
          onClick={() => props.onActivate(props.chips.haltsPrevented.nav)}
        >
          <span aria-hidden="true">{CHIP_GLYPH['halts-prevented']}</span>
          <span class={props.only === 'halts' ? '' : 'hidden sm:inline'}>
            {props.chips.haltsPrevented.label}
          </span>
        </button>
      </Show>
      <Show
        when={props.only !== 'halts' && (!props.hideEmpty || props.chips.changesRecorded.count > 0)}
      >
        <button
          type="button"
          class={chipClass}
          data-testid={props.chips.changesRecorded.testId}
          data-nav-target={props.chips.changesRecorded.nav.target}
          data-nav-route={props.chips.changesRecorded.nav.route}
          title="Manage recorded changes and reclaim disk space"
          aria-label={props.chips.changesRecorded.label}
          onClick={() => props.onActivate(props.chips.changesRecorded.nav)}
        >
          <span aria-hidden="true">{CHIP_GLYPH['changes-recorded']}</span>
          <span class="hidden sm:inline">{props.chips.changesRecorded.label}</span>
        </button>
      </Show>
    </div>
  );
};
