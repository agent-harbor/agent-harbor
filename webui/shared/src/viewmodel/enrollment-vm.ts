/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Login-enrollment ViewModel (Credential-Automation M13/M17).
 *
 * After an Add-account sign-in completes with a pending hard-credential
 * enrollment, the Credentials page shows an enrollment step: one row per
 * requested credential (passkey / authenticator code / email channel /
 * long-lived token) with its state, and the exact command that establishes
 * them. The ceremonies run on the host that holds the account's browser
 * profile and vault, in a window the developer sees, never inside the server,
 * so the page displays that command and polls
 * `GET /api/v1/login-requests/{id}/enrollment` for progress
 * (`specs/Hard-Credential-Enrollment-and-Transfer.md` §1.5.2).
 *
 * This module is framework-free and secret-free by construction: it copies only
 * the known metadata fields of the response (factor kinds and states), and it
 * shows a command only if it has the one expected shape, so a malformed server
 * answer can neither inject text into a copied shell command nor smuggle a
 * secret-looking field through to the view.
 */

import type {
  LoginEnrollmentFactor,
  LoginEnrollmentFactorState,
  LoginEnrollmentStatusResponse,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

/** Seconds between status polls while an enrollment is pending. */
export const ENROLLMENT_POLL_INTERVAL_MS = 2000;

/**
 * The only command shape the page displays and offers to copy. The request id
 * is the server's login-request id (a decimal integer today; hex and dashes
 * are tolerated for a future UUID id), never anything a shell would interpret.
 */
const COMMAND_PATTERN = /^ah credentials enroll --request [0-9a-fA-F-]{1,64}$/;

/**
 * What the developer sees for each credential. Each entry is a getter, so the
 * label is formatted in the current locale when it is read.
 */
export const ENROLLMENT_FACTOR_LABEL: Record<LoginEnrollmentFactor, string> = {
  get passkey() {
    return format(t`Agent Harbor passkey`);
  },
  get totp() {
    return format(t`Authenticator (2FA) code generator`);
  },
  get email_channel() {
    return format(t`Sign-in email forwarding address`);
  },
  get setup_token() {
    return format(t`Long-lived access token`);
  },
};

/** Display text of each state (getters: formatted when read). */
export const ENROLLMENT_STATE_LABEL: Record<LoginEnrollmentFactorState, string> = {
  get pending() {
    return format(t({ ctx: 'credential enrollment state' })`Waiting`);
  },
  get established() {
    return format(t({ ctx: 'credential enrollment state' })`Set up`);
  },
  get failed() {
    return format(t`Failed - run the command again`);
  },
};

/** One credential row of the enrollment step. */
export interface EnrollmentFactorRow {
  factor: LoginEnrollmentFactor;
  label: string;
  status: LoginEnrollmentFactorState;
  statusLabel: string;
}

/** Everything the enrollment step renders. */
export interface EnrollmentRenderModel {
  /** `none`: nothing to show. */
  state: 'none' | 'pending' | 'complete';
  headline: string;
  /** The command to run on the profile's host, or null when nothing is pending. */
  command: string | null;
  /** Extension flags the pending credentials need, as short sentences. */
  flagHints: string[];
  rows: EnrollmentFactorRow[];
  /** Whether the page should keep polling. */
  polling: boolean;
}

const FACTORS: readonly LoginEnrollmentFactor[] = [
  'passkey',
  'totp',
  'email_channel',
  'setup_token',
];
const STATES: readonly LoginEnrollmentFactorState[] = ['pending', 'established', 'failed'];

/**
 * Extension flags per credential, shown only while that credential is not set
 * up. The flags themselves are command syntax a translation keeps unchanged.
 */
const FLAG_HINT: Partial<Record<LoginEnrollmentFactor, () => string>> = {
  passkey: () =>
    format(
      t({
        comment: '--pages and <file> are command-line syntax; keep them unchanged.',
      })`--pages <file>: a JSON file describing the provider's passkey page (a window opens on that computer).`,
    ),
  totp: () =>
    format(
      t({
        comment:
          '--pages, <file> and --totp-key-stdin are command-line syntax; keep them unchanged.',
      })`--pages <file>: the provider's authenticator-app setup page, or --totp-key-stdin to paste your setup key.`,
    ),
  email_channel: () =>
    format(
      t({
        comment: '--server and <name> are command-line syntax; keep them unchanged.',
      })`--server <name>: the Agent Harbor server that receives the forwarded mail.`,
    ),
  setup_token: () =>
    format(
      t({
        comment: '--consent-url and <url> are command-line syntax; keep them unchanged.',
      })`--consent-url <url>: the provider's CLI-token consent page.`,
    ),
};

/** Whether the page should poll the status route for `response`. */
export function shouldPollEnrollment(
  response: Pick<LoginEnrollmentStatusResponse, 'state'> | undefined,
): boolean {
  return response?.state === 'pending';
}

/**
 * Project a status response to its render model. Unknown factor kinds or states
 * are dropped rather than rendered, and only whitelisted fields are read.
 */
export function toEnrollmentRenderModel(
  response: LoginEnrollmentStatusResponse | undefined,
): EnrollmentRenderModel {
  if (!response || (response.state !== 'pending' && response.state !== 'complete')) {
    return {
      state: 'none',
      headline: '',
      command: null,
      flagHints: [],
      rows: [],
      polling: false,
    };
  }
  const rows: EnrollmentFactorRow[] = [];
  for (const entry of response.factors ?? []) {
    if (!FACTORS.includes(entry.factor) || !STATES.includes(entry.status)) continue;
    rows.push({
      factor: entry.factor,
      label: ENROLLMENT_FACTOR_LABEL[entry.factor],
      status: entry.status,
      statusLabel: ENROLLMENT_STATE_LABEL[entry.status],
    });
  }
  const complete = response.state === 'complete';
  const command =
    !complete && typeof response.command === 'string' && COMMAND_PATTERN.test(response.command)
      ? response.command
      : null;
  const flagHints = complete
    ? []
    : rows
        .filter(row => row.status !== 'established')
        .map(row => FLAG_HINT[row.factor]?.())
        .filter((hint): hint is string => hint !== undefined);
  return {
    state: response.state,
    headline: complete
      ? format(t`Your sign-in credentials are set up`)
      : format(t`One more step: set up your sign-in credentials`),
    command,
    flagHints,
    rows,
    polling: !complete,
  };
}
