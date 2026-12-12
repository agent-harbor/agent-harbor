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
import { format, t } from '../../l10n';

/** The priority chip's tooltip: "Urgent priority" for the chip's own label. */
function priorityTitle(level: string): string {
  return format(
    t({ comment: 'level: the priority chip label (Urgent, High, Low)' })`${level} priority`,
  );
}

/** Each level's tone of the one `.chip` (app.css). */
const priorityClass: Record<PriorityTone, string> = {
  urgent: 'chip-error',
  high: 'chip-waiting',
  low: 'chip-neutral',
};

const warmthClass: Record<WarmthTone, string> = {
  warm: 'chip-warning',
  expiring: 'chip-waiting',
  cold: 'chip-active',
};

const chipBase = 'chip';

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
          title={priorityTitle(chip().label)}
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
              ? format(
                  t`Prompt cache still warm: answering before it expires resumes from the cache`,
                )
              : chip().tone === 'expiring'
                ? format(t`Cache likely to expire before you finish`)
                : format(t`Prompt cache expired`)
          }
        >
          {chip().label}
        </span>
      )}
    </Show>
  );
}
