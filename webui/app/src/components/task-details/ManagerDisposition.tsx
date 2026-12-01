/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the Manager did with a question, on its row (TDP-AREQ26; FM-AREQ55):
 * one chip with the Manager's disc ("Reframed by the Manager", …), the
 * "Manager composing" state with its Stop, and a passed-on item's note.
 */

import { Show, type JSX } from 'solid-js';
import { RoleDisc } from '@agent-harbor/webui-shared/components/task-details/AgentAvatar';

import { MANAGER_CHIP_LABEL, type ManagerChipKind } from '../../viewmodel/reframed-question-vm';

/**
 * One chip in the Design System's chip style (`.chip`, app.css "Chips"): the
 * `MG` glyph, then what the Manager did, on the Manager's tint.
 */
export function ManagerDispositionChip(props: { kind: ManagerChipKind }): JSX.Element {
  return (
    <span class="chip chip-manager" data-testid="manager-disposition-chip" data-kind={props.kind}>
      <RoleDisc role="manager" />
      {MANAGER_CHIP_LABEL[props.kind]}
    </span>
  );
}

/**
 * "Manager composing" with its Stop (FM-AREQ55 "The operator always sees the
 * Manager at work and can act first"): the original question stays open to
 * answer meanwhile. The dot's pulse is `.motion-running`, which stands still
 * while motion is off.
 */
export function ManagerComposing(props: { onStop?: () => void; stopping?: boolean }): JSX.Element {
  return (
    <span
      class="flex h-7 flex-none items-center gap-1.5 text-xs text-secondary"
      role="status"
      data-testid="manager-composing"
    >
      <span class="chip chip-manager">
        <span
          class="motion-running h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--lane-7)] [animation-duration:calc(var(--motion-duration-cycle)*2)]"
          aria-hidden="true"
        />
        <RoleDisc role="manager" />
        Manager composing
      </span>
      <Show when={props.onStop}>
        <button
          type="button"
          class="btn btn-secondary btn-sm h-6"
          disabled={props.stopping}
          aria-label="Stop the Manager composing"
          data-testid="manager-composing-stop"
          onClick={() => props.onStop?.()}
        >
          {props.stopping ? 'Stopping…' : 'Stop'}
        </button>
      </Show>
    </span>
  );
}

/**
 * A passed-on item's Manager note: one line of plain secondary text above the
 * agent's question, with no border and no left rule; the full note is its
 * tooltip.
 */
export function ManagerNote(props: { note: string }): JSX.Element {
  return (
    <p
      class="m-0 truncate px-2 pt-1.5 text-xs text-secondary"
      title={props.note}
      data-testid="manager-note"
    >
      {props.note}
    </p>
  );
}
