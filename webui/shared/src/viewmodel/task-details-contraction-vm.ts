/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The session's contraction record as the task page's Contraction panel
 * shows it (specs/WebUI-Task-Details-Page.md, "The contraction record";
 * specs/Named-Starting-Points.md, "A contracted session (NSP4)" and
 * "Eligibility at admission (NSP5)").
 *
 * A session started from a named starting point keeps a remaining selection
 * of the starting point's closure. Which repositories it removed, what
 * happens to the cache artifacts derived from them, and why, are recorded in
 * the session's admitted execution contract (`contract.contraction` of
 * `GET /api/v1/sessions/{id}/execution-contract`). Each removed repository is
 * shown with its own reason (`removalReasons[repo]`, recorded when admission
 * offered the contraction), else the record's single `reason` (a contraction
 * the caller chose). A session over the full selection records an empty
 * contraction and the panel says so. Pure: built from the contract record.
 *
 * The texts are the canonical ones of the contract type
 * (`ContractContraction::display_lines` in crates/ah-rest-api-contract), which
 * the CLI and the TUI print, so every surface says the same words:
 * "starting point <sp> (<mode> cache, artifact <id>)", "removed <repo>:
 * <reason>" or "full selection: nothing removed", "remaining a, b",
 * "removed artifacts …", "rebuilt artifacts …", "reason: …".
 *
 * Localization: `lines` and each removed repository's `text` are those
 * canonical record lines, the CLI's output that the panel copies to the
 * clipboard, so they stay English in every locale (specs/Localization.md,
 * "Never-localized outputs"). The words the panel shows on their own, the
 * full-selection notice and the missing-reason fallback in `reason`, are
 * localized ({@link fullSelectionLabel}, {@link noReasonRecordedLabel}).
 */

import type { ContractContraction, ExecutionContractRecord } from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

/**
 * The canonical (English) record line that replaces the removed repositories
 * when nothing was removed. The panel shows {@link fullSelectionLabel} instead.
 */
export const FULL_SELECTION_LABEL = 'full selection: nothing removed';

/** The canonical (English) record text for a removed repository whose record carries no reason. */
export const NO_REASON_RECORDED = 'no reason recorded';

/** Shown instead of the removed repositories when nothing was removed, in the current locale. */
export function fullSelectionLabel(): string {
  return format(t`full selection: nothing removed`);
}

/** Shown for a removed repository whose record carries no reason (a malformed record), localized. */
export function noReasonRecordedLabel(): string {
  return format(t`no reason recorded`);
}

export interface ContractionRemovedRepository {
  repository: string;
  reason: string;
  /** `removed <repository>: <reason>`, the canonical line. */
  text: string;
}

export interface ContractionPanelVM {
  kind: 'contraction-panel';
  startingPoint: string;
  artifact: string;
  cacheMode: string;
  remainingRepositories: string[];
  /** Each removed repository with why it was removed; empty for the full selection. */
  removedRepositories: ContractionRemovedRepository[];
  /** Composable backend: the removed repositories' own artifacts. */
  removedArtifacts: string[];
  /** Whole-workspace backend: the publication's artifact, rebuilt over the remaining selection. */
  rebuiltArtifacts: string[];
  /** The session keeps the full selection: nothing removed. */
  fullSelection: boolean;
  /** The canonical lines, in order (`ContractContraction::display_lines`). */
  lines: string[];
}

/** Why `repository` was removed: its own reason, else the record's, else none. */
export function contractionRemovalReason(
  contraction: ContractContraction,
  repository: string,
): string | undefined {
  // As `display_lines`: the repository's own reason, else the record's.
  return contraction.removalReasons?.[repository] ?? contraction.reason;
}

/** The Contraction panel's view model, or null when the session has no contraction record. */
export function buildContractionPanel(
  record: ExecutionContractRecord | null | undefined,
): ContractionPanelVM | null {
  const contraction = record?.contract?.contraction;
  if (!contraction) return null;
  const removed = contraction.removedRepositories ?? [];
  const removedArtifacts = contraction.removedArtifacts ?? [];
  const rebuiltArtifacts = contraction.rebuiltArtifacts ?? [];
  const removedRepositories = removed.map(repository => {
    const recorded = contractionRemovalReason(contraction, repository);
    // `reason` is shown on its own (localized fallback); `text` is the
    // canonical English record line.
    const reason = recorded ?? noReasonRecordedLabel();
    return { repository, reason, text: `removed ${repository}: ${recorded ?? NO_REASON_RECORDED}` };
  });
  const remaining = contraction.remainingRepositories ?? [];
  const lines = [
    `starting point ${contraction.startingPoint} (${contraction.cacheMode} cache, artifact ${contraction.artifact})`,
    ...(removed.length === 0 ? [FULL_SELECTION_LABEL] : removedRepositories.map(r => r.text)),
    `remaining ${remaining.join(', ')}`,
  ];
  if (removedArtifacts.length > 0) lines.push(`removed artifacts ${removedArtifacts.join(', ')}`);
  if (rebuiltArtifacts.length > 0) lines.push(`rebuilt artifacts ${rebuiltArtifacts.join(', ')}`);
  if (contraction.reason !== undefined) lines.push(`reason: ${contraction.reason}`);
  return {
    kind: 'contraction-panel',
    startingPoint: contraction.startingPoint,
    artifact: contraction.artifact,
    cacheMode: contraction.cacheMode,
    remainingRepositories: [...remaining],
    removedRepositories,
    removedArtifacts: [...removedArtifacts],
    rebuiltArtifacts: [...rebuiltArtifacts],
    // As the canonical lines: nothing removed is the full selection.
    fullSelection: removed.length === 0,
    lines,
  };
}
