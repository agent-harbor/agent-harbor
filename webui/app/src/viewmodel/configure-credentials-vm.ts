/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Configure Credentials wizard view-model (Department SaaS Connectors M6,
 * `specs/Department-SaaS-Connectors.md` "WebUI Surface", the Configure
 * Credentials paragraph; operator decision H).
 *
 * Pure presentation logic — no SolidJS imports. For one connector card it
 * lists every credential the manifest declares, the session credentials
 * (`[[credentials]]`) first and then the executor credentials
 * (`[[executor_credentials]]`), each with:
 *
 * - the exact `ah credentials add` command that seals it under its declared
 *   `service` (decision H). The command is the catalog's `addCommand`, which
 *   the server generates with the same function as the
 *   `ah workspace init --with` setup hint (`Credential::add_command` in
 *   `crates/ah-extensions/src/schema.rs`), so the two surfaces word it
 *   identically; it is never assembled here. It prints `--client-id <ID>`
 *   for every OAuth credential, as the hint does, including services the CLI
 *   has no sign-in profile for: that is an open operator question
 *   (`issues/2026-11-19-connector-hints-pass-client-id-to-services-without-an-oauth-sign-in-profile.org`),
 *   which the route text below states without deciding;
 * - how the command obtains the secret (an OAuth sign-in or a prompted
 *   token), the scopes the manifest declares, and its role;
 * - its state, from the same credential status the card's health badge reads
 *   (`GET /api/v1/extensions/{name}/credential-status`, decision R). That
 *   endpoint reports session credentials only, so an executor credential's
 *   state is "not reported" — an open operator question
 *   (`issues/2026-11-20-the-connector-credential-status-omits-the-executor-write-credentials.org`)
 *   this file does not answer. In particular a connector whose only
 *   credential is an executor one (QuickBooks under operator option 4)
 *   still has a step to take: "nothing to set up" is said only when the
 *   manifest declares no credential of either role.
 *
 * Nothing here seals anything, and the page never takes a secret: the spec
 * names no endpoint through which the WebUI could seal one (the in-browser
 * sealing question is in the M6 Outstanding Tasks). No input or output of
 * this module is a secret — the catalog and the status endpoint return none.
 */

import type { ConnectorDeclaredCredentialNode } from '@agent-harbor/rest-client';
import type { ConnectorCard } from './department-connectors-vm';
import type { CredentialHealth, CredentialRow } from './connector-credential-health-vm';

/** Whether a launch's session or only the approved-call executor uses a credential. */
export type CredentialRole = 'session' | 'executor';

/** How `ah credentials add` obtains the secret for a credential of this kind. */
export type SealingRoute = 'oauth-sign-in' | 'prompted-secret';

/** A credential's state, as far as the server reports it. */
export type WizardCredentialStatus =
  /** The status request has not answered yet. */
  | { kind: 'checking' }
  /** The server reported this credential. */
  | {
      kind: 'reported';
      state: CredentialRow['state'];
      /** Ready to use: sealed, released to a host and not expired. */
      ready: boolean;
      /** What is wrong, when something is. */
      problem?: string | undefined;
      /** The OAuth access-token expiry (ISO 8601), when the bundle records one. */
      expiresAt?: string | undefined;
      /** The hosts the broker would release it to. */
      intersectedHosts?: string[] | undefined;
    }
  /** The status could not be read (a locked vault, no vault, a failed request). */
  | { kind: 'unavailable'; reason: string }
  /** An executor credential: the status endpoint does not report these. */
  | { kind: 'not-reported' }
  /** A session credential the status answer does not list (catalog and status disagree). */
  | { kind: 'not-in-status' };

/** One step of the wizard: one declared credential. */
export interface WizardStep {
  /** 1-based position among all steps. */
  index: number;
  role: CredentialRole;
  name: string;
  /** The vault service it is sealed under (decision H). */
  service?: string | undefined;
  kind: string;
  /** The scopes the manifest declares. */
  scopes: string[];
  /** The exact command to run, from the catalog. */
  addCommand: string;
  route: SealingRoute;
  /** One sentence: how the command obtains the secret. */
  routeText: string;
  /** One sentence: who uses the credential. */
  roleText: string;
  status: WizardCredentialStatus;
}

/** What the wizard shows for one connector. */
export interface ConfigureCredentialsModel {
  connector: string;
  title: string;
  /** Session credentials first, then executor credentials, each in manifest order. */
  steps: WizardStep[];
  sessionCount: number;
  executorCount: number;
  /** True only when the manifest declares no credential of either role. */
  nothingToSetUp: boolean;
  /** One line summarising where the connector stands. */
  summary: string;
}

/** The sealing route of a credential kind, as `ah credentials add` takes it. */
export function sealingRoute(kind: string): SealingRoute {
  return kind === 'oauth_subscription' ? 'oauth-sign-in' : 'prompted-secret';
}

/** What a kind's secret is called in prose. */
function secretNoun(kind: string): string {
  switch (kind) {
    case 'api_key':
      return 'API key';
    case 'bearer_token':
      return 'token';
    default:
      return 'secret';
  }
}

/** How the command obtains the secret; never asks for it on this page. */
export function routeText(kind: string): string {
  if (sealingRoute(kind) === 'oauth-sign-in') {
    return (
      'OAuth: replace <ID> with the client id of the application you registered with the ' +
      'provider; where `ah credentials add` has a sign-in for the service it opens the ' +
      "provider's sign-in and seals the token bundle, otherwise it prompts for a token " +
      'obtained elsewhere. The vault passphrase is asked in the terminal.'
    );
  }
  return (
    `The command prompts in the terminal for the ${secretNoun(kind)} and the vault passphrase, ` +
    'then seals it. Never paste the secret into this page.'
  );
}

/** Who uses a credential of this role. */
export function roleText(role: CredentialRole): string {
  return role === 'session'
    ? "Session credential: a launch with this connector gives the agent's session only a " +
        'placeholder; the broker releases the secret to the allowed hosts.'
    : 'Executor-only, write-scoped: only the server’s executor of an approved call uses it, ' +
        'never an agent session. The server does not report its status yet.';
}

/** The state of a session credential named `name`, from the card's health. */
export function sessionCredentialStatus(
  name: string,
  health: CredentialHealth | undefined,
): WizardCredentialStatus {
  if (health === undefined || health.kind === 'loading') return { kind: 'checking' };
  if (health.kind === 'none-declared') return { kind: 'not-in-status' };
  if (health.kind === 'unavailable') {
    // A locked or unreadable vault still lists the credential (state
    // `unknown`); the reason is what the operator acts on.
    return { kind: 'unavailable', reason: health.reason };
  }
  const row = health.credentials.find(credential => credential.name === name);
  if (!row) return { kind: 'not-in-status' };
  return {
    kind: 'reported',
    state: row.state,
    ready: row.state === 'sealed' && row.problem === undefined,
    problem: row.problem,
    expiresAt: row.expiresAt,
    intersectedHosts: row.intersectedHosts,
  };
}

function step(
  index: number,
  role: CredentialRole,
  credential: ConnectorDeclaredCredentialNode,
  status: WizardCredentialStatus,
): WizardStep {
  return {
    index,
    role,
    name: credential.name,
    service: credential.service,
    kind: credential.kind,
    scopes: credential.scopes,
    addCommand: credential.addCommand,
    route: sealingRoute(credential.kind),
    routeText: routeText(credential.kind),
    roleText: roleText(role),
    status,
  };
}

function plural(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? '' : 's'}`;
}

/** The summary line of a model. */
function summarize(steps: WizardStep[], health: CredentialHealth | undefined): string {
  const session = steps.filter(s => s.role === 'session');
  const executor = steps.filter(s => s.role === 'executor');
  if (session.length === 0 && executor.length === 0) {
    return 'This connector declares no credentials: there is nothing to set up.';
  }
  const parts: string[] = [];
  if (session.length > 0) {
    if (health === undefined || health.kind === 'loading') {
      parts.push(`${plural(session.length, 'session credential')}: checking`);
    } else if (health.kind === 'unavailable') {
      parts.push(`${plural(session.length, 'session credential')}: status unavailable`);
    } else {
      const ready = session.filter(s => s.status.kind === 'reported' && s.status.ready).length;
      parts.push(`${ready} of ${plural(session.length, 'session credential')} ready`);
    }
  } else {
    parts.push('no session credentials');
  }
  if (executor.length > 0) {
    parts.push(`${plural(executor.length, 'executor credential')} (status not reported)`);
  }
  return `${parts.join('; ')}.`;
}

/**
 * The wizard of `card`, given the card's credential health (the badge's own
 * answer, so the wizard and the badge never disagree).
 */
export function configureCredentialsModel(
  card: Pick<ConnectorCard, 'name' | 'title' | 'credentials' | 'executorCredentials'>,
  health: CredentialHealth | undefined,
): ConfigureCredentialsModel {
  const steps: WizardStep[] = [
    ...card.credentials.map((credential, i) =>
      step(i + 1, 'session', credential, sessionCredentialStatus(credential.name, health)),
    ),
    ...card.executorCredentials.map((credential, i) =>
      step(card.credentials.length + i + 1, 'executor', credential, { kind: 'not-reported' }),
    ),
  ];
  return {
    connector: card.name,
    title: card.title,
    steps,
    sessionCount: card.credentials.length,
    executorCount: card.executorCredentials.length,
    nothingToSetUp: steps.length === 0,
    summary: summarize(steps, health),
  };
}

/** The short label of a step's status. */
export function statusLabel(status: WizardCredentialStatus): string {
  switch (status.kind) {
    case 'checking':
      return 'checking…';
    case 'reported':
      return status.ready ? 'ready' : (status.problem ?? status.state);
    case 'unavailable':
      return 'status unavailable';
    case 'not-reported':
      return 'status not reported by the server';
    case 'not-in-status':
      return 'not in the server’s credential status';
  }
}
