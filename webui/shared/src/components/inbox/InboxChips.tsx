/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox's chips (specs/Inbox-Prioritization.md § "WebUI Changes"):
 *
 * - **PriorityChip**: the session's level; nothing for `normal`.
 * - **WarmthChip**: the prompt cache's state, with the countdown on an item's
 *   page ("warm 3:12") and in minutes on a card ("warm 12m"); "likely warm"
 *   for a learned estimate; nothing for neutral or unknown surfaces.
 *
 * Both take their text from the inbox view model, so a chip never says
 * anything the model did not decide. Neither shows money: the server never
 * sends one.
 */

import { Show, type JSX } from 'solid-js';

import type { SessionCacheWarmth, SessionPriority } from '@agent-harbor/rest-client';
import {
  priorityChip,
  warmthChip,
  type PriorityTone,
  type WarmthTone,
} from '../../viewmodel/inbox-vm.js';

const priorityClass: Record<PriorityTone, string> = {
  urgent: 'bg-status-error-bg text-status-error-text border-status-error/50',
  high: 'bg-status-waiting-bg text-status-waiting-text border-status-waiting/50',
  low: 'bg-surface-hover/40 text-muted border-bdr-subtle',
};

const warmthClass: Record<WarmthTone, string> = {
  warm: 'bg-status-warning-bg text-status-warning-text border-status-warning/40',
  expiring: 'bg-status-waiting-bg text-status-waiting-text border-status-waiting/40',
  cold: 'bg-status-active-bg text-status-active-text border-status-active/30',
};

const chipBase =
  'inline-flex items-center gap-1 rounded border px-1.5 py-0.5 font-mono text-[10px] font-semibold';

export interface PriorityChipProps {
  priority: SessionPriority | undefined;
}

/** The priority chip; renders nothing for `normal`. */
export function PriorityChip(props: PriorityChipProps): JSX.Element {
  return (
    <Show when={priorityChip(props.priority)}>
      {chip => (
        <span
          class={`${chipBase} ${priorityClass[chip().tone]}`}
          data-testid="priority-chip"
          data-priority={chip().level}
          title={`${chip().label} priority`}
        >
          {chip().label}
        </span>
      )}
    </Show>
  );
}

export interface WarmthChipProps {
  warmth: SessionCacheWarmth | undefined;
  /** The server's now in milliseconds (the countdown's reference). */
  serverNowMs: number;
  /** A card's compact indicator ("warm 12m") instead of the countdown. */
  compact?: boolean;
}

/** The warmth chip; renders nothing when there is nothing to say. */
export function WarmthChip(props: WarmthChipProps): JSX.Element {
  return (
    <Show when={warmthChip(props.warmth, props.serverNowMs, props.compact ?? false)}>
      {chip => (
        <span
          class={`${chipBase} ${warmthClass[chip().tone]}`}
          data-testid="warmth-chip"
          data-warmth={chip().tone}
          title={
            chip().tone === 'warm'
              ? 'Prompt cache still warm: answering before it expires resumes from the cache'
              : chip().tone === 'expiring'
                ? 'Cache likely to expire before you finish'
                : 'Prompt cache expired'
          }
        >
          {chip().label}
        </span>
      )}
    </Show>
  );
}
