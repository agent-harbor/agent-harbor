/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Credentials ViewModel
 *
 * Pure helper functions for credential management display logic in the WebUI.
 * These functions transform API-level Credential data into
 * view-ready state without framework dependencies.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer.
 *
 * **Usage**:
 * ```typescript
 * import { getCredentialStatusColor, groupByAgentType, formatCredentialAge } from './credentials-vm.js';
 *
 * const color = getCredentialStatusColor('active');
 * const grouped = groupByAgentType(credentials);
 * const age = formatCredentialAge('2026-01-15T10:00:00Z');
 * ```
 */

import type {
  Credential,
  CredentialStatus,
  CredentialHealthView,
  CredentialFactorView,
  CredentialBrowserSessionView,
  ExecutorHealthEntry,
  RefreshUrgency,
  CredentialKind,
} from '@agent-harbor/rest-client';

// =============================================================================
// Type Display Helpers
// =============================================================================

/**
 * Returns a semantic color token for a credential status.
 *
 * @param status - Credential status
 * @returns Semantic color token name
 */
export function getCredentialStatusColor(status: CredentialStatus): string {
  switch (status) {
    case 'active':
      return 'green';
    case 'expired':
      return 'amber';
    case 'invalid':
      return 'red';
  }
}

/**
 * Returns a human-readable label for a credential status.
 *
 * @param status - Credential status
 * @returns Display label (e.g., "Active", "Expired")
 */
export function getCredentialStatusLabel(status: CredentialStatus): string {
  switch (status) {
    case 'active':
      return 'Active';
    case 'expired':
      return 'Expired';
    case 'invalid':
      return 'Invalid';
  }
}

/**
 * Returns an icon identifier for an agent type.
 *
 * Maps known agent types to specific icons; unknown types get a generic icon.
 *
 * @param agentType - Agent type string (e.g., "Claude Code", "GitHub Copilot")
 * @returns Icon name suitable for the design system
 */
export function getAgentTypeIcon(agentType: string): string {
  const normalized = agentType.toLowerCase();

  if (normalized.includes('claude')) return 'bot';
  if (normalized.includes('copilot') || normalized.includes('github')) return 'github';
  if (normalized.includes('codex') || normalized.includes('openai')) return 'cpu';
  if (normalized.includes('gemini') || normalized.includes('google')) return 'sparkles';

  return 'key';
}

// =============================================================================
// Formatting
// =============================================================================

/**
 * Formats a credential creation date as a human-readable age.
 *
 * - Under 1 day: "Today"
 * - Under 7 days: "Xd ago"
 * - Under 30 days: "Xw ago"
 * - Under 365 days: "Xmo ago"
 * - Otherwise: "Xy ago"
 *
 * @param createdAt - ISO 8601 timestamp
 * @param now - Current time (injectable for testing)
 * @returns Formatted age string
 */
export function formatCredentialAge(createdAt: string, now?: Date): string {
  const created = new Date(createdAt);
  const current = now ?? new Date();
  const diffMs = current.getTime() - created.getTime();
  const diffDays = Math.floor(diffMs / 86400000);

  if (diffDays < 1) {
    return 'Today';
  }

  if (diffDays < 7) {
    return `${diffDays}d ago`;
  }

  const diffWeeks = Math.floor(diffDays / 7);
  if (diffDays < 30) {
    return `${diffWeeks}w ago`;
  }

  const diffMonths = Math.floor(diffDays / 30);
  if (diffDays < 365) {
    return `${diffMonths}mo ago`;
  }

  const diffYears = Math.floor(diffDays / 365);
  return `${diffYears}y ago`;
}

// =============================================================================
// Grouping
// =============================================================================

/**
 * Groups credentials by their agent type.
 *
 * @param credentials - Array of credentials
 * @returns Record mapping agent type strings to their credentials
 */
export function groupByAgentType(credentials: Credential[]): Record<string, Credential[]> {
  const groups: Record<string, Credential[]> = {};

  for (const credential of credentials) {
    const key = credential.agentType;
    if (!groups[key]) {
      groups[key] = [];
    }
    groups[key]!.push(credential);
  }

  return groups;
}

// =============================================================================
// Credential Health ViewModel (Credential-Automation M12/M13)
// =============================================================================
//
// These transform the metadata-only `CredentialHealthView` (per-executor
// urgency / expiry / telemetry) into view-ready semantic state. As with the
// wire types, NONE of these functions accept or emit a token, cookie value,
// seed, or any sealed byte — the never-render-secret invariant is preserved by
// projecting only the whitelisted health fields (see `toCredentialRenderModel`
// and `SECRET_FIELD_PATTERN`).

/** Semantic severity buckets, least → most urgent. Mapped to colors in the View. */
export type UrgencySeverity = 'ok' | 'info' | 'warn' | 'critical';

/** A view-ready urgency projection: a human label plus a semantic severity. */
export interface UrgencyDisplay {
  label: string;
  severity: UrgencySeverity;
}

/**
 * Rank an urgency least → most urgent (0..3). Used to sort/reduce lineages so
 * the credential's worst lineage drives the row's overall status.
 */
export function urgencyRank(urgency: RefreshUrgency): number {
  switch (urgency) {
    case 'none':
      return 0;
    case 'rotation-due':
      return 1;
    case 'expiry-re-login':
      return 2;
    case 'reactive-invalidation':
      return 3;
  }
}

/**
 * Project a refresh urgency into a view-ready label + semantic severity.
 */
export function formatUrgency(urgency: RefreshUrgency): UrgencyDisplay {
  switch (urgency) {
    case 'none':
      return { label: 'Healthy', severity: 'ok' };
    case 'rotation-due':
      return { label: 'Rotation due', severity: 'info' };
    case 'expiry-re-login':
      return { label: 'Re-login soon', severity: 'warn' };
    case 'reactive-invalidation':
      return { label: 'Needs attention', severity: 'critical' };
  }
}

/**
 * The credential's overall (worst) urgency across every lineage. A credential
 * with no lineages reports `none`.
 */
export function worstUrgency(credential: CredentialHealthView): RefreshUrgency {
  let worst: RefreshUrgency = 'none';
  for (const entry of credential.executors) {
    if (urgencyRank(entry.urgency) > urgencyRank(worst)) {
      worst = entry.urgency;
    }
  }
  return worst;
}

/** A human label for a lineage recovery state (`healthy`/`recovering`/...). */
export function healthLabel(health: string): string {
  switch (health) {
    case 'healthy':
      return 'Healthy';
    case 'recovering':
      return 'Recovering';
    case 'needs-attention':
      return 'Needs attention';
    default:
      return health;
  }
}

/** A human label for a credential kind. */
export function credentialKindLabel(kind: CredentialKind): string {
  switch (kind) {
    case 'static-key':
      return 'Static key';
    case 'long-lived-issued-token':
      return 'Long-lived token';
    case 'rotating-token':
      return 'Rotating token';
    case 'browser-session':
      return 'Browser session';
  }
}

/** Display label for one executor lineage (a shared kind has no executor id). */
export function executorLabel(entry: ExecutorHealthEntry): string {
  return entry.executor ?? 'Shared (fleet-wide)';
}

/**
 * Format a credential/session expiry as a short human string.
 *
 * - no timestamp → "—"
 * - already past → "Expired"
 * - under a minute → "<1m"
 * - otherwise the largest coarse unit ("in 3d", "in 5h", "in 20m")
 */
export function formatExpiry(expiresAt?: string, now?: Date): string {
  if (!expiresAt) return '—';
  const expiry = new Date(expiresAt);
  const current = now ?? new Date();
  const diffMs = expiry.getTime() - current.getTime();

  if (diffMs <= 0) return 'Expired';

  const minutes = Math.floor(diffMs / 60000);
  if (minutes < 1) return '<1m';
  if (minutes < 60) return `in ${minutes}m`;

  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `in ${hours}h`;

  const days = Math.floor(hours / 24);
  return `in ${days}d`;
}

/**
 * A semantic severity for an expiry timestamp, so the View can color the
 * expiry column consistently with urgency.
 *
 * - past → critical
 * - within an hour → critical
 * - within a day → warn
 * - within a week → info
 * - otherwise → ok
 */
export function expirySeverity(expiresAt?: string, now?: Date): UrgencySeverity {
  if (!expiresAt) return 'ok';
  const expiry = new Date(expiresAt);
  const current = now ?? new Date();
  const diffMs = expiry.getTime() - current.getTime();

  if (diffMs <= 0) return 'critical';
  const hours = diffMs / 3600000;
  if (hours <= 1) return 'critical';
  if (hours <= 24) return 'warn';
  if (hours <= 24 * 7) return 'info';
  return 'ok';
}

/**
 * Format a last-refresh timestamp as a short "… ago" string, or "Never" when
 * AH has never re-minted this lineage.
 */
export function formatLastRefresh(lastRefresh?: string, now?: Date): string {
  if (!lastRefresh) return 'Never';
  const refreshed = new Date(lastRefresh);
  const current = now ?? new Date();
  const diffMs = current.getTime() - refreshed.getTime();

  if (diffMs < 0) return 'Just now';
  const minutes = Math.floor(diffMs / 60000);
  if (minutes < 1) return 'Just now';
  if (minutes < 60) return `${minutes}m ago`;

  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h ago`;

  const days = Math.floor(hours / 24);
  return `${days}d ago`;
}

/**
 * Groups credential-health views by their agent CLI name, so the matrix can
 * render one section per agent.
 */
export function groupCredentialsByAgent(
  credentials: CredentialHealthView[],
): Record<string, CredentialHealthView[]> {
  const groups: Record<string, CredentialHealthView[]> = {};
  for (const credential of credentials) {
    const key = credential.agent;
    if (!groups[key]) {
      groups[key] = [];
    }
    groups[key]!.push(credential);
  }
  return groups;
}

/** The recovery action the planner recommends for a credential. */
export type RecommendedActionKind = 'none' | 'refresh' | 'rotate' | 'reset';

/** A structured planner recommendation for one credential. */
export interface RecommendedAction {
  action: RecommendedActionKind;
  label: string;
  reason: string;
}

/**
 * The planner recommendation for a credential, derived from its worst lineage
 * urgency:
 *
 * - `reactive-invalidation` → re-run the login flow (a 401/403 was observed).
 * - `expiry-re-login`       → refresh now ahead of the expiry.
 * - `rotation-due`          → rotate the static key.
 * - `none`                  → no action needed.
 */
export function recommendAction(credential: CredentialHealthView): RecommendedAction {
  switch (worstUrgency(credential)) {
    case 'reactive-invalidation':
      return {
        action: 'refresh',
        label: 'Refresh now',
        reason: 'A 401/403 was observed for this credential — re-run the login flow to recover.',
      };
    case 'expiry-re-login':
      return {
        action: 'refresh',
        label: 'Refresh now',
        reason: 'The identity session is at or near expiry — re-login ahead of it.',
      };
    case 'rotation-due':
      return {
        action: 'rotate',
        label: 'Rotate',
        reason: 'The static key is older than its rotation policy allows.',
      };
    case 'none':
      return {
        action: 'none',
        label: 'Healthy',
        reason: 'No AH-driven action is needed.',
      };
  }
}

/** A reset recommendation for a credential exhibiting a reactive fault. */
export interface ResetRecommendation {
  recommended: boolean;
  reason: string;
}

/**
 * Whether the planner recommends trying a provider-side reset (usage-meter
 * clear) for this credential. A reactively-invalidated lineage may be a
 * provider usage-meter exhaustion rather than a genuine credential fault, so
 * the reset is offered alongside Refresh-now. The actual reset endpoint is
 * provider-gated and refuses with `400` when the provider has no meter.
 */
export function getResetRecommendation(credential: CredentialHealthView): ResetRecommendation {
  const reactive = credential.executors.some(
    e => e.reactive_unauthorized || e.urgency === 'reactive-invalidation',
  );
  if (reactive) {
    return {
      recommended: true,
      reason:
        'This credential hit a reactive fault; if the provider exposes a usage meter, a reset may clear it.',
    };
  }
  return { recommended: false, reason: '' };
}

// -----------------------------------------------------------------------------
// NEVER-RENDER-SECRET invariant
// -----------------------------------------------------------------------------

/**
 * Field-name fragments that would indicate secret credential material. The
 * render model must never carry a key matching this pattern, and no viewmodel
 * function returns such bytes. Used by the security-invariant unit test.
 */
export const SECRET_FIELD_PATTERN = /(secret|token|cookie|seed|password|access[_-]?key|sealed)/i;

/**
 * The whitelisted, secret-free projection of a credential-health view for the
 * render layer. Only these fields are ever handed to the View; any extra field
 * present on the raw wire object (a rogue/forward-compat `secret`, `token`,
 * `cookie`, …) is dropped here, so the render path structurally cannot expose
 * credential plaintext.
 */
export interface CredentialRenderModel {
  id: string;
  account: string;
  agent: string;
  kind: CredentialKind;
  kindLabel: string;
  shared: boolean;
  worstUrgency: UrgencyDisplay;
  recommendation: RecommendedAction;
  reset: ResetRecommendation;
  executors: Array<{
    executor: string;
    urgency: UrgencyDisplay;
    health: string;
    healthLabel: string;
    expiresLabel: string;
    expirySeverity: UrgencySeverity;
    lastRefreshLabel: string;
    mintCount?: number;
    reactiveUnauthorized: boolean;
  }>;
}

/**
 * Build the secret-free render model for a credential. Only whitelisted health
 * fields are copied; nothing derived from a secret is read (the wire type has
 * none), and any unexpected field on the input object is ignored.
 */
export function toCredentialRenderModel(credential: CredentialHealthView): CredentialRenderModel {
  return {
    id: credential.id,
    account: credential.account,
    agent: credential.agent,
    kind: credential.kind,
    kindLabel: credentialKindLabel(credential.kind),
    shared: credential.shared,
    worstUrgency: formatUrgency(worstUrgency(credential)),
    recommendation: recommendAction(credential),
    reset: getResetRecommendation(credential),
    executors: credential.executors.map(entry => {
      const model: CredentialRenderModel['executors'][number] = {
        executor: executorLabel(entry),
        urgency: formatUrgency(entry.urgency),
        health: entry.health,
        healthLabel: healthLabel(entry.health),
        expiresLabel: formatExpiry(entry.expires_at),
        expirySeverity: expirySeverity(entry.expires_at),
        lastRefreshLabel: formatLastRefresh(entry.last_refresh),
        reactiveUnauthorized: entry.reactive_unauthorized,
      };
      if (entry.mint_count !== undefined) {
        model.mintCount = entry.mint_count;
      }
      return model;
    }),
  };
}

/** A 2FA factor projected for display — metadata only, never a seed/code. */
export interface FactorRenderModel {
  id: string;
  kind: string;
  kindLabel: string;
  autonomy: string;
  createdAt: string;
}

/** A human label for a 2FA factor kind. */
export function factorKindLabel(kind: string): string {
  switch (kind.toLowerCase()) {
    case 'totp':
      return 'Authenticator (TOTP)';
    case 'passkey':
      return 'Passkey';
    case 'email':
      return 'Email code';
    default:
      return kind;
  }
}

/** Project a 2FA factor for display — copies only metadata, never secrets. */
export function toFactorRenderModel(factor: CredentialFactorView): FactorRenderModel {
  return {
    id: factor.id,
    kind: factor.kind,
    kindLabel: factorKindLabel(factor.kind),
    autonomy: factor.autonomy,
    createdAt: factor.created_at,
  };
}

/** Whether a captured browser session can be migrated to another executor. */
export function isSessionMigratable(session: CredentialBrowserSessionView): boolean {
  return session.migratability === 'migratable';
}

/** A human label for a browser-session migratability verdict. */
export function migratabilityLabel(migratability: string): string {
  switch (migratability) {
    case 'migratable':
      return 'Migratable';
    case 'device-bound':
      return 'Device-bound';
    default:
      return migratability;
  }
}
