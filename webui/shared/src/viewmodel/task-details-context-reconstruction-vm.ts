/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { format, t } from '../l10n';

type OptionalString = string | null | undefined;

export interface TaskDetailsContextReconstructionInput {
  contextReconstruction?: OptionalString;
  contextReconstructionWarning?: OptionalString;
}

export interface TaskDetailsContextReconstructionHintVM {
  kind: 'context-reconstruction-hint';
  /** The reconstruction method the session reports (`replay`). */
  method: string;
  /** Short text shown in the hint. */
  label: string;
  /** The warning the server raised with the reconstruction, when any. */
  warning?: string;
}

function trimString(value: OptionalString): string | undefined {
  const trimmed = value?.trim();
  return trimmed ? trimmed : undefined;
}

/**
 * Builds the Task Details hint for a session whose agent context was not
 * resumed but reconstructed (specs/Agent-Time-Travel.md: a SessionBranch
 * restored by prompt replay is annotated `contextReconstruction: "replay"`
 * and the UI surfaces a hint). Returns `null` for a session without the
 * annotation.
 */
export function buildTaskDetailsContextReconstructionHint(
  input: TaskDetailsContextReconstructionInput | null | undefined,
): TaskDetailsContextReconstructionHintVM | null {
  const method = trimString(input?.contextReconstruction);
  if (!method) return null;

  const hint: TaskDetailsContextReconstructionHintVM = {
    kind: 'context-reconstruction-hint',
    method,
    // `method` is the server's reconstruction-method key, shown as it is.
    label:
      method === 'replay'
        ? format(t`Context replayed`)
        : format(
            t({ comment: 'method: the context reconstruction method key' })`Context: ${method}`,
          ),
  };
  const warning = trimString(input?.contextReconstructionWarning);
  if (warning !== undefined) {
    hint.warning = warning;
  }
  return hint;
}
