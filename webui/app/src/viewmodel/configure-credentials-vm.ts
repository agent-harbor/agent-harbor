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
 *   (`GET /api/v1/extensions/{name}/credential-status`, decision R), matched
 *   by name and role. The status reports both roles (the operator's ruling
 *   of 2026-11-23 on M4's QuickBooks credential-card question), so a
 *   connector whose only credential is an executor one (QuickBooks under
 *   operator option 4) shows that credential's state; "nothing to set up"
 *   is said only when the manifest declares no credential of either role.
 *   A server that predates `role` lists no executor credential, and only
 *   then is an executor credential's state "not reported by this server".
 *
 * Nothing here seals anything, and the page never takes a secret: the spec
 * names no endpoint through which the WebUI could seal one (the in-browser
 * sealing question is in the M6 Outstanding Tasks). No input or output of
 * this module is a secret — the catalog and the status endpoint return none.
 */

import type {
  ConnectorDeclaredCredentialNode,
  DeclaredCredentialRole,
} from '@agent-harbor/rest-client';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';
import type { ConnectorCard } from './department-connectors-vm';
import type { CredentialHealth, CredentialRow } from './connector-credential-health-vm';

/** Whether a launch's session or only the approved-call executor uses a credential. */
export type CredentialRole = DeclaredCredentialRole;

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
  /** An executor credential a server from before `role` does not report. */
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

/** How the command obtains the secret; never asks for it on this page. */
export function routeText(kind: string): string {
  if (sealingRoute(kind) === 'oauth-sign-in') {
    // The command's name is code, kept out of the translated text.
    const command = '`ah credentials add`';
    return format(
      t({
        comment:
          '<ID> is the placeholder in the command shown above it, kept as written; command is the CLI command `ah credentials add`',
      })`OAuth: replace <ID> with the client id of the application you registered with the provider; where ${command} has a sign-in for the service it opens the provider's sign-in and seals the token bundle, otherwise it prompts for a token obtained elsewhere. The vault passphrase is asked in the terminal.`,
    );
  }
  // One whole sentence per kind of secret, so each can be worded in full.
  switch (kind) {
    case 'api_key':
      return format(
        t`The command prompts in the terminal for the API key and the vault passphrase, then seals it. Never paste the secret into this page.`,
      );
    case 'bearer_token':
      return format(
        t`The command prompts in the terminal for the token and the vault passphrase, then seals it. Never paste the secret into this page.`,
      );
    default:
      return format(
        t`The command prompts in the terminal for the secret and the vault passphrase, then seals it. Never paste the secret into this page.`,
      );
  }
}

/** Who uses a credential of this role. */
export function roleText(role: CredentialRole): string {
  return role === 'session'
    ? format(
        t`Session credential: a launch with this connector gives the agent's session only a placeholder; the broker releases the secret to the allowed hosts.`,
      )
    : format(
        t`Executor-only, write-scoped: only the server’s executor of an approved call uses it, never an agent session. Approved calls fail while it is not sealed.`,
      );
}

/**
 * The state of the credential named `name` of `role`, from the card's
 * health. A session credential the answer omits is `not-in-status` (catalog
 * and status disagree); an executor credential it omits is `not-reported`,
 * because only a server from before `role` omits them.
 */
export function credentialStatus(
  name: string,
  role: CredentialRole,
  health: CredentialHealth | undefined,
): WizardCredentialStatus {
  if (health === undefined || health.kind === 'loading') return { kind: 'checking' };
  const absent: WizardCredentialStatus =
    role === 'executor' ? { kind: 'not-reported' } : { kind: 'not-in-status' };
  if (health.kind === 'none-declared') return absent;
  const row = health.credentials.find(
    credential => credential.name === name && credential.role === role,
  );
  if (health.kind === 'unavailable') {
    // A locked or unreadable vault still lists the credential (state
    // `unknown`); the reason is what the operator acts on. A failed request
    // lists none, and its reason applies to every credential.
    if (role === 'executor' && !row && health.credentials.length > 0) return absent;
    return { kind: 'unavailable', reason: health.reason };
  }
  if (!row) return absent;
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

/** Where the steps of one role stand, as far as the server reports it. */
type RoleState =
  | { kind: 'checking' }
  | { kind: 'not-reported' }
  | { kind: 'unavailable' }
  | { kind: 'reported'; ready: number };

function roleState(steps: WizardStep[]): RoleState {
  if (steps.some(s => s.status.kind === 'checking')) return { kind: 'checking' };
  if (steps.some(s => s.status.kind === 'not-reported')) return { kind: 'not-reported' };
  if (steps.some(s => s.status.kind === 'unavailable')) return { kind: 'unavailable' };
  const ready = steps.filter(s => s.status.kind === 'reported' && s.status.ready).length;
  return { kind: 'reported', ready };
}

/**
 * The summary of the session steps, e.g. "1 of 2 session credentials ready".
 * Each state and role is one whole message, pluralised on the step count.
 */
function summarizeSession(steps: WizardStep[]): string {
  const count = steps.length;
  const state = roleState(steps);
  switch (state.kind) {
    case 'checking':
      return format(
        tn('{$count} session credential: checking', '{$count} session credentials: checking', {
          count,
        }),
      );
    case 'not-reported':
      return format(
        tn(
          '{$count} session credential (status not reported by this server)',
          '{$count} session credentials (status not reported by this server)',
          { count },
        ),
      );
    case 'unavailable':
      return format(
        tn(
          '{$count} session credential: status unavailable',
          '{$count} session credentials: status unavailable',
          {
            count,
          },
        ),
      );
    case 'reported': {
      const ready = state.ready;
      return format(
        tn(
          '{$ready} of {$count} session credential ready',
          '{$ready} of {$count} session credentials ready',
          {
            count,
            ready,
          },
        ),
      );
    }
  }
}

/** The summary of the executor steps, e.g. "0 of 1 executor credential ready". */
function summarizeExecutor(steps: WizardStep[]): string {
  const count = steps.length;
  const state = roleState(steps);
  switch (state.kind) {
    case 'checking':
      return format(
        tn('{$count} executor credential: checking', '{$count} executor credentials: checking', {
          count,
        }),
      );
    case 'not-reported':
      return format(
        tn(
          '{$count} executor credential (status not reported by this server)',
          '{$count} executor credentials (status not reported by this server)',
          { count },
        ),
      );
    case 'unavailable':
      return format(
        tn(
          '{$count} executor credential: status unavailable',
          '{$count} executor credentials: status unavailable',
          {
            count,
          },
        ),
      );
    case 'reported': {
      const ready = state.ready;
      return format(
        tn(
          '{$ready} of {$count} executor credential ready',
          '{$ready} of {$count} executor credentials ready',
          {
            count,
            ready,
          },
        ),
      );
    }
  }
}

/** The summary line of a model. */
function summarize(steps: WizardStep[]): string {
  const session = steps.filter(s => s.role === 'session');
  const executor = steps.filter(s => s.role === 'executor');
  if (session.length === 0 && executor.length === 0) {
    return format(t`This connector declares no credentials: there is nothing to set up.`);
  }
  const sessionPart =
    session.length > 0 ? summarizeSession(session) : format(t`no session credentials`);
  if (executor.length === 0) {
    return format(
      t({
        comment: 'The connector summary line: where its session credentials stand',
      })`${sessionPart}.`,
    );
  }
  const executorPart = summarizeExecutor(executor);
  return format(
    t({
      comment:
        'The connector summary line: where its session credentials stand; where its executor credentials stand',
    })`${sessionPart}; ${executorPart}.`,
  );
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
      step(i + 1, 'session', credential, credentialStatus(credential.name, 'session', health)),
    ),
    ...card.executorCredentials.map((credential, i) =>
      step(
        card.credentials.length + i + 1,
        'executor',
        credential,
        credentialStatus(credential.name, 'executor', health),
      ),
    ),
  ];
  return {
    connector: card.name,
    title: card.title,
    steps,
    sessionCount: card.credentials.length,
    executorCount: card.executorCredentials.length,
    nothingToSetUp: steps.length === 0,
    summary: summarize(steps),
  };
}

/** The short label of a step's status. */
export function statusLabel(status: WizardCredentialStatus): string {
  switch (status.kind) {
    case 'checking':
      return format(t`checking…`);
    case 'reported':
      // The problem and the state are the server's words, shown as sent.
      return status.ready
        ? format(t({ comment: 'A credential is ready to use' })`ready`)
        : (status.problem ?? status.state);
    case 'unavailable':
      return format(t`status unavailable`);
    case 'not-reported':
      return format(t`status not reported by this server`);
    case 'not-in-status':
      return format(t`not in the server’s credential status`);
  }
}
