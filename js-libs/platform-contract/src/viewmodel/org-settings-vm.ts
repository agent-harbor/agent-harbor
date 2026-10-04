/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Organization Settings ViewModel (M13)
 *
 * Pure, framework-agnostic logic for the org settings page: name validation,
 * default-settings handling, delete confirmation, date formatting, and the
 * org-deletion saga status presentation. No SolidJS / DOM dependencies — every
 * function is a plain input→output transform that is unit-tested in isolation
 * and consumed by the view components (`OrgSettingsPage` / `DangerZone`).
 *
 * The org-deletion helpers are the load-bearing part of M13's "deletion is a
 * JOB, not an instant delete" contract: they translate an {@link OrgDeletionJob}
 * status into the human-facing labels the DangerZone renders (the irreversible
 * cutover, the retained evidence categories, any operator-action failures, and
 * final completion) so the UI NEVER shows "rows disappeared".
 */

import type { OrgSettings, UpdateOrgRequest, OrgDeletionJob } from '@agent-harbor/rest-client';

export type { OrgSettings, UpdateOrgRequest, OrgDeletionJob };

// =============================================================================
// API seam
// =============================================================================

/**
 * The rest-client slice the org-settings page needs. Injected as a prop so the
 * page is host-agnostic (the open-dashboard shell supplies its `apiClient`,
 * Storybook + tests supply fakes), exactly like the M5 `TeamApi` seam.
 */
export interface OrgSettingsApi {
  getOrgSettings(orgId: string): Promise<OrgSettings>;
  updateOrgSettings(orgId: string, data: UpdateOrgRequest): Promise<OrgSettings>;
  deleteOrg(orgId: string, confirmation: { confirmSlug: string }): Promise<OrgDeletionJob>;
  getOrgDeletionStatus(orgId: string, jobId: string): Promise<OrgDeletionJob>;
}

// =============================================================================
// Validation
// =============================================================================

/**
 * Validates an organization name.
 * @returns Error message string, or null when valid.
 */
export function validateOrgName(name: string): string | null {
  if (!name.trim()) {
    return 'Organization name is required';
  }
  if (name.length > 255) {
    return 'Organization name must be 255 characters or fewer';
  }
  return null;
}

/**
 * Validates an optional logo URL. Empty is allowed (clears the logo); a
 * non-empty value must be an absolute http(s) URL.
 * @returns Error message string, or null when valid.
 */
export function validateLogoUrl(url: string): string | null {
  const trimmed = url.trim();
  if (!trimmed) {
    return null;
  }
  if (!/^https?:\/\/.+/i.test(trimmed)) {
    return 'Logo URL must be an absolute http(s) URL';
  }
  return null;
}

/**
 * Validates the delete confirmation slug against the actual org slug.
 * Comparison is case-sensitive and must be an exact match.
 */
export function validateDeleteConfirmation(inputSlug: string, actualSlug: string): boolean {
  return inputSlug === actualSlug;
}

// =============================================================================
// Formatting
// =============================================================================

/**
 * Formats an ISO date string into a human-readable "Created on" label.
 * @example formatOrgCreatedDate("2026-04-19T10:00:00Z") => "Created on Apr 19, 2026"
 */
export function formatOrgCreatedDate(dateStr: string): string {
  try {
    const date = new Date(dateStr);
    const formatted = date.toLocaleDateString('en-US', {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
    });
    return `Created on ${formatted}`;
  } catch {
    return `Created on ${dateStr}`;
  }
}

/** Format an ISO timestamp as a readable date+time, falling back to the raw value. */
export function formatTimestamp(iso: string | null | undefined): string {
  if (!iso) {
    return '';
  }
  try {
    return new Date(iso).toLocaleString('en-US', {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    });
  } catch {
    return iso;
  }
}

// =============================================================================
// Org-deletion saga presentation
// =============================================================================

/** The ordered saga steps, used to render a progress checklist. */
export const DELETION_STEPS: { state: string; label: string }[] = [
  { state: 'draining_sessions', label: 'Draining active sessions' },
  { state: 'terminating_executors', label: 'Terminating managed executors' },
  { state: 'closing_billing', label: 'Closing billing (cancel subscription, archive customer)' },
  { state: 'retaining_evidence', label: 'Retaining compliance evidence' },
  { state: 'purging', label: 'Purging organization data' },
];

const STATE_ORDER: Record<string, number> = {
  queued: 0,
  draining_sessions: 1,
  terminating_executors: 2,
  closing_billing: 3,
  retaining_evidence: 4,
  purging: 5,
  completed: 6,
};

/**
 * Classify a saga step relative to the job's current state, so the UI can render
 * a done/active/pending checklist.
 */
export function deletionStepStatus(
  job: OrgDeletionJob,
  stepState: string,
): 'done' | 'active' | 'pending' {
  const current = STATE_ORDER[job.state] ?? 0;
  const step = STATE_ORDER[stepState] ?? 0;
  if (job.completed || current > step) {
    return 'done';
  }
  if (current === step) {
    return 'active';
  }
  return 'pending';
}

/**
 * A single, human-readable headline for the saga's current state. Deliberately
 * never says the org "was deleted" instantly — it reflects the JOB semantics.
 */
export function deletionHeadline(job: OrgDeletionJob): string {
  if (job.completed) {
    return 'Organization deletion complete';
  }
  if (isBlockedOnFollowUps(job)) {
    return job.pastCutover
      ? 'Deletion paused past the point of no return — follow-up required'
      : 'Deletion paused — follow-up required before billing can close';
  }
  if (job.pastCutover) {
    return 'Deletion in progress — past the point of no return';
  }
  switch (job.state) {
    case 'queued':
      return 'Deletion job queued';
    case 'draining_sessions':
      return 'Draining active sessions…';
    case 'terminating_executors':
      return 'Terminating managed executors…';
    case 'closing_billing':
      return 'Closing billing…';
    default:
      return 'Deletion in progress…';
  }
}

/**
 * The irreversible-cutover message: once billing is closed the org can no longer
 * be recovered. Returns null until the cutover is crossed.
 */
export function cutoverMessage(job: OrgDeletionJob): string | null {
  if (!job.pastCutover || !job.cutoverAt) {
    return null;
  }
  return `Point of no return crossed at ${formatTimestamp(job.cutoverAt)}. This organization can no longer be recovered.`;
}

/**
 * Whether the saga recorded any operator-action follow-ups. A non-empty list
 * means something must be finished manually (e.g. a billing close that
 * errored). Most follow-ups do not stop the cutover/purge, but two kinds hold
 * the job where it is (see {@link isBlockedOnFollowUps}): one recorded at
 * `terminating_executors` (a host not confirmed gone, or a resource of the
 * organization still live) and one recorded at `purging` (a resource that went
 * live after the cutover). The server re-drives a held job on its own, and a
 * repeated delete request returns the same job rather than starting another.
 */
export function hasOperatorFollowUps(job: OrgDeletionJob): boolean {
  return Array.isArray(job.failures) && job.failures.length > 0;
}

/**
 * Whether the job is held at its current step by a follow-up recorded there:
 * it will not advance until that follow-up is resolved, so the UI must not
 * present it as ordinary progress.
 */
export function isBlockedOnFollowUps(job: OrgDeletionJob): boolean {
  return (
    !job.completed &&
    Array.isArray(job.failures) &&
    job.failures.some((failure: { step: string }) => failure.step === job.state)
  );
}

/** A human label for a retained evidence category. */
export function retainedCategoryLabel(category: string): string {
  switch (category) {
    case 'admin_audit_log':
      return 'Audit log';
    case 'usage_ledger':
      return 'Usage records';
    case 'invoices':
      return 'Invoices';
    case 'org_deletion_jobs':
      return 'Deletion record';
    default:
      return category;
  }
}
