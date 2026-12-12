/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Connector credential health view-model (Department SaaS Connectors M6,
 * operator decision R; `specs/Department-SaaS-Connectors.md` "WebUI Surface").
 *
 * Pure presentation logic — no SolidJS imports. It turns an Extension's
 * credential status (`GET /api/v1/extensions/{name}/credential-status`,
 * `specs/REST-Service/API.md` §"Extensions") into the vault credential health
 * badge a connector card shows — `Connected`, `Token Expired` or
 * `Needs Setup` — and one row per declared credential. The answer lists the
 * session credentials and then the executor credentials, each with its
 * `role` (the operator's ruling of 2026-11-23 on M4's QuickBooks
 * credential-card question), and every rule applies to both roles: a missing
 * executor credential is `Needs Setup`, because every approved write-gated
 * call would fail at execution. An entry without `role`, from a server that
 * predates it, is a session credential. The rules are the spec's, first that
 * applies:
 *
 * 1. no declared credential of either role: no badge;
 * 2. a vault the server cannot read, or a failed request: no badge, and the
 *    reason;
 * 3. a credential missing, ambiguous, or sealed but released to no host:
 *    `Needs Setup`;
 * 4. a sealed OAuth access token that has expired: `Token Expired` (a stored
 *    refresh token does not change it: until the brokered launch path exists
 *    nothing refreshes the token a launch injects);
 * 5. otherwise `Connected`.
 *
 * The status endpoint returns no secret, so nothing here can show one.
 */

import type {
  DeclaredCredentialRole,
  DeclaredCredentialStatus,
  ExtensionCredentialStatusResponse,
} from '@agent-harbor/rest-client';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

/**
 * The three badges of the spec. The values are identities (the spec's names,
 * also used as keys); show one with {@link credentialHealthBadgeLabel}.
 */
export type CredentialHealthBadge = 'Connected' | 'Token Expired' | 'Needs Setup';

const BADGE_LABELS: Record<CredentialHealthBadge, Msg> = {
  Connected: t({ ctx: 'credential health badge' })`Connected`,
  'Token Expired': t({ ctx: 'credential health badge' })`Token Expired`,
  'Needs Setup': t({ ctx: 'credential health badge' })`Needs Setup`,
};

/** The text of a credential health badge, in the current locale. */
export function credentialHealthBadgeLabel(badge: CredentialHealthBadge): string {
  return format(BADGE_LABELS[badge]);
}

/** The role of a status entry: `session` when an older server sent none. */
export function credentialRole(credential: DeclaredCredentialStatus): DeclaredCredentialRole {
  return credential.role ?? 'session';
}

/** One declared credential as the card lists it. */
export interface CredentialRow {
  name: string;
  /** Who uses it; `session` for an entry an older server sent without one. */
  role: DeclaredCredentialRole;
  kind: string;
  state: DeclaredCredentialStatus['state'];
  /** The vault service of the sealed entry. */
  service?: string | undefined;
  /** The access-token expiry as an ISO 8601 instant, for an OAuth bundle that records one. */
  expiresAt?: string | undefined;
  /** For a sealed connector credential: the hosts the broker would release it to. */
  intersectedHosts?: string[] | undefined;
  /** What is wrong with it, when something is; `undefined` when it is ready. */
  problem?: string | undefined;
}

/** What a connector card shows about its credentials. */
export type CredentialHealth =
  /** Still loading. */
  | { kind: 'loading' }
  /** The Extension declares no credential: there is nothing to set up. */
  | { kind: 'none-declared' }
  /** The status could not be determined; no badge is shown. */
  | { kind: 'unavailable'; reason: string; credentials: CredentialRow[] }
  /** The badge, computed from every declared credential. */
  | { kind: 'badge'; badge: CredentialHealthBadge; credentials: CredentialRow[] };

/** The problem of one declared credential, by the spec's rules 3 and 4. */
function credentialProblem(credential: DeclaredCredentialStatus): string | undefined {
  switch (credential.state) {
    case 'missing':
      return format(t`not sealed in the vault`);
    case 'ambiguous':
      return format(t`several vault entries share this name; a launch refuses it`);
    case 'unknown':
      return format(t`its vault state is unknown`);
    case 'sealed':
      if (credential.intersectedHosts !== undefined && credential.intersectedHosts.length === 0) {
        return format(t`released to no host: its sealed hosts and the connector's share none`);
      }
      if (credential.oauth?.expired) return format(t`the access token has expired`);
      return undefined;
    default:
      return format(t`its vault state is not one this client knows`);
  }
}

/** The row of one declared credential. */
export function credentialRow(credential: DeclaredCredentialStatus): CredentialRow {
  const expiresAt = credential.oauth?.expiresAt;
  return {
    name: credential.name,
    role: credentialRole(credential),
    kind: credential.kind,
    state: credential.state,
    service: credential.service,
    expiresAt: expiresAt === undefined ? undefined : new Date(expiresAt * 1000).toISOString(),
    intersectedHosts: credential.intersectedHosts,
    problem: credentialProblem(credential),
  };
}

/** Whether a declared credential, of either role, needs setting up (rule 3). */
function needsSetup(credential: DeclaredCredentialStatus): boolean {
  if (credential.state === 'missing' || credential.state === 'ambiguous') return true;
  if (credential.state !== 'sealed') return true;
  return credential.intersectedHosts !== undefined && credential.intersectedHosts.length === 0;
}

/** Compute the health a card shows from the status the server answered. */
export function credentialHealth(status: ExtensionCredentialStatusResponse): CredentialHealth {
  if (status.credentials.length === 0) return { kind: 'none-declared' };
  const credentials = status.credentials.map(credentialRow);
  if (status.vault === 'locked' || status.vault === 'unreadable') {
    // The problem is the server's own text, shown as it sent it.
    const problem = status.vaultProblem;
    const reason =
      status.vault === 'locked'
        ? problem
          ? t({
              comment: "problem is the server's explanation, in its own words.",
            })`The server cannot unlock its vault: ${problem}`
          : t`The server cannot unlock its vault`
        : problem
          ? t({
              comment: "problem is the server's explanation, in its own words.",
            })`The server cannot read its vault: ${problem}`
          : t`The server cannot read its vault`;
    return { kind: 'unavailable', reason: format(reason), credentials };
  }
  if (status.credentials.some(needsSetup)) {
    return { kind: 'badge', badge: 'Needs Setup', credentials };
  }
  if (status.credentials.some(credential => credential.oauth?.expired === true)) {
    return { kind: 'badge', badge: 'Token Expired', credentials };
  }
  return { kind: 'badge', badge: 'Connected', credentials };
}

/** Reads one Extension's credential status. */
export type GetExtensionCredentialStatus = (
  name: string,
) => Promise<ExtensionCredentialStatusResponse>;

/** The HTTP status of a client error, when it carries one. */
function errorStatus(error: unknown): number | undefined {
  if (error !== null && typeof error === 'object' && 'status' in error) {
    const status = (error as { status: unknown }).status;
    return typeof status === 'number' ? status : undefined;
  }
  return undefined;
}

/** Load and compute one connector's credential health. Never rejects: failures are states. */
export async function loadCredentialHealth(
  get: GetExtensionCredentialStatus,
  name: string,
): Promise<CredentialHealth> {
  try {
    return credentialHealth(await get(name));
  } catch (error) {
    if (errorStatus(error) === 404) {
      return {
        kind: 'unavailable',
        reason: format(
          t`This server does not report credential status (a multi-tenant server, or one with no device vault)`,
        ),
        credentials: [],
      };
    }
    return {
      kind: 'unavailable',
      reason:
        error instanceof Error ? error.message : format(t`Failed to load the credential status`),
      credentials: [],
    };
  }
}
