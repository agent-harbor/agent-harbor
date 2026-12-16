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

import { format, t } from '../l10n';

// =============================================================================
// Shared words (also used by channels-vm.ts)
// =============================================================================

/** `Never`: a time that has not happened (last used, last refreshed). */
export function neverLabel(): string {
  return format(t({ ctx: 'last used or refreshed' })`Never`);
}

/** `5m ago`: whole minutes in the past, abbreviated. */
export function minutesAgoLabel(count: number): string {
  // Strings in these helpers, so any count reads as `String(n)` did (no grouping).
  const minutes = String(count);
  return format(
    t({ comment: 'minutes: whole minutes in the past (abbreviated "m")' })`${minutes}m ago`,
  );
}

/** `5h ago`: whole hours in the past, abbreviated. */
export function hoursAgoLabel(count: number): string {
  const hours = String(count);
  return format(t({ comment: 'hours: whole hours in the past (abbreviated "h")' })`${hours}h ago`);
}

/** `5d ago`: whole days in the past, abbreviated. */
export function daysAgoLabel(count: number): string {
  // A string, so a long-ago day count reads `1234d` rather than `1,234d`.
  const days = String(count);
  return format(t({ comment: 'days: whole days in the past (abbreviated "d")' })`${days}d ago`);
}

/** `Expired`: a credential, or its expiry, that has passed. */
function expiredLabel(): string {
  return format(t({ ctx: 'credential' })`Expired`);
}

/** `Healthy`: a credential or lineage that needs nothing. */
function healthyLabel(): string {
  return format(t({ ctx: 'credential health' })`Healthy`);
}

/** `Needs attention`: a credential or lineage a person must recover. */
function needsAttentionLabel(): string {
  return format(t({ ctx: 'credential health' })`Needs attention`);
}

/** `Refresh now`: the recommended recovery action. */
function refreshNowLabel(): string {
  return format(t`Refresh now`);
}

/** `Just now`: a refresh less than a minute ago. */
function justNowLabel(): string {
  return format(t`Just now`);
}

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
      return format(t({ ctx: 'credential status' })`Active`);
    case 'expired':
      return expiredLabel();
    case 'invalid':
      return format(t({ ctx: 'credential status' })`Invalid`);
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
    return format(t`Today`);
  }

  if (diffDays < 7) {
    return daysAgoLabel(diffDays);
  }

  const diffWeeks = Math.floor(diffDays / 7);
  if (diffDays < 30) {
    return format(
      t({ comment: 'diffWeeks: whole weeks in the past (abbreviated "w")' })`${diffWeeks}w ago`,
    );
  }

  const diffMonths = Math.floor(diffDays / 30);
  if (diffDays < 365) {
    return format(
      t({
        comment: 'diffMonths: whole months in the past (abbreviated "mo")',
      })`${diffMonths}mo ago`,
    );
  }

  // A string, so a far-past date reads `1234y` rather than `1,234y`.
  const diffYears = String(Math.floor(diffDays / 365));
  return format(
    t({ comment: 'diffYears: whole years in the past (abbreviated "y")' })`${diffYears}y ago`,
  );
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
      return { label: healthyLabel(), severity: 'ok' };
    case 'rotation-due':
      return { label: format(t`Rotation due`), severity: 'info' };
    case 'expiry-re-login':
      return { label: format(t`Re-login soon`), severity: 'warn' };
    case 'reactive-invalidation':
      return { label: needsAttentionLabel(), severity: 'critical' };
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
      return healthyLabel();
    case 'recovering':
      return format(t({ ctx: 'credential health' })`Recovering`);
    case 'needs-attention':
      return needsAttentionLabel();
    default:
      return health;
  }
}

/** A human label for a credential kind. */
export function credentialKindLabel(kind: CredentialKind): string {
  switch (kind) {
    case 'static-key':
      return format(t`Static key`);
    case 'long-lived-issued-token':
      return format(t`Long-lived token`);
    case 'rotating-token':
      return format(t`Rotating token`);
    case 'browser-session':
      return format(t`Browser session`);
  }
}

/** Display label for one executor lineage (a shared kind has no executor id). */
export function executorLabel(entry: ExecutorHealthEntry): string {
  return entry.executor ?? format(t`Shared (fleet-wide)`);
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

  if (diffMs <= 0) return expiredLabel();

  const minutes = Math.floor(diffMs / 60000);
  if (minutes < 1)
    return format(t({ comment: 'Less than one minute left (abbreviated "m")' })`<1m`);
  if (minutes < 60) {
    return format(
      t({ comment: 'minutes: whole minutes until expiry (abbreviated "m")' })`in ${minutes}m`,
    );
  }

  const hours = Math.floor(minutes / 60);
  if (hours < 24) {
    return format(
      t({ comment: 'hours: whole hours until expiry (abbreviated "h")' })`in ${hours}h`,
    );
  }

  // A string, so a far expiry reads `1234d` rather than `1,234d`.
  const days = String(Math.floor(hours / 24));
  return format(t({ comment: 'days: whole days until expiry (abbreviated "d")' })`in ${days}d`);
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
  if (!lastRefresh) return neverLabel();
  const refreshed = new Date(lastRefresh);
  const current = now ?? new Date();
  const diffMs = current.getTime() - refreshed.getTime();

  if (diffMs < 0) return justNowLabel();
  const minutes = Math.floor(diffMs / 60000);
  if (minutes < 1) return justNowLabel();
  if (minutes < 60) return minutesAgoLabel(minutes);

  const hours = Math.floor(minutes / 60);
  if (hours < 24) return hoursAgoLabel(hours);

  return daysAgoLabel(Math.floor(hours / 24));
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
        label: refreshNowLabel(),
        reason: format(
          t`A 401/403 was observed for this credential — re-run the login flow to recover.`,
        ),
      };
    case 'expiry-re-login':
      return {
        action: 'refresh',
        label: refreshNowLabel(),
        reason: format(t`The identity session is at or near expiry — re-login ahead of it.`),
      };
    case 'rotation-due':
      return {
        action: 'rotate',
        label: format(t({ ctx: 'verb' })`Rotate`),
        reason: format(t`The static key is older than its rotation policy allows.`),
      };
    case 'none':
      return {
        action: 'none',
        label: healthyLabel(),
        reason: format(t`No AH-driven action is needed.`),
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
      reason: format(
        t`This credential hit a reactive fault; if the provider exposes a usage meter, a reset may clear it.`,
      ),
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
    /** The executor's label, in the current locale ("Shared (fleet-wide)" for a shared kind). */
    executor: string;
    /**
     * The executor id as the server sent it, absent for a shared kind: what a
     * caller passes back (a refresh), never the label, which is translated.
     */
    executorId?: string;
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
      if (entry.executor != null) {
        model.executorId = entry.executor;
      }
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
      return format(t`Authenticator (TOTP)`);
    case 'passkey':
      return format(t`Passkey`);
    case 'email':
      return format(t`Email code`);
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
      return format(t`Migratable`);
    case 'device-bound':
      return format(t`Device-bound`);
    default:
      return migratability;
  }
}
