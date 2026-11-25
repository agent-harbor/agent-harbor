/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the Credentials & Sessions page (`/portal/credentials`,
 * Credential-Automation M13) is given (WTA-AREQ4): the daemon's
 * local-credentials, login-request, login-surface and account calls, and the
 * clipboard the enrollment command is copied to. The live set is the REST
 * client and `navigator.clipboard`; a story or test supplies stand-ins
 * (`stand-ins/credentials.ts`).
 */

import type { apiClient } from '../../lib/api';

export type CredentialsApi = Pick<
  typeof apiClient,
  | 'addCredentialFactor'
  | 'createAccount'
  | 'createLoginRequest'
  | 'deleteCredentialFactor'
  | 'deleteCredentialHealth'
  | 'getCredentialBrowserSession'
  | 'getLoginCapabilities'
  | 'getLoginEnrollment'
  | 'getLoginProviders'
  | 'getLoginRequest'
  | 'getLoginSurface'
  | 'heartbeatLoginSurface'
  | 'listCredentialFactors'
  | 'listCredentialHealth'
  | 'listLoginRequests'
  | 'refreshCredential'
  | 'resetCredential'
  | 'setCredentialBrowserSession'
  | 'transitionLoginRequest'
  | 'verifyCredential'
>;

/** A factor's kind and autonomy as the CredentialsManager names them. */
export type CredentialFactorKind = string;
export type CredentialFactorAutonomy = string;

export interface CredentialsPageServices {
  api: CredentialsApi;
  clipboard: { writeText(text: string): Promise<void> };
}
