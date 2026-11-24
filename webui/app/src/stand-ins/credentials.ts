/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in services for the Credentials & Sessions page (WTA-AREQ10), and the
 * credential fixtures the CredentialsManager component stories show: a shared
 * Claude token (healthy, one TOTP factor) and a rotating Codex token (one
 * executor near expiry, one invalidated, a migratable browser session).
 * Actions answer as the daemon does and re-reads return the same lineages;
 * the add-account flow offers Claude and Codex and starts a login request
 * whose surface never becomes ready (no remote browser in a story).
 */

import type {
  CredentialBrowserSessionView,
  CredentialFactorView,
  CredentialHealthView,
  LoginCapabilitiesResponse,
} from '@agent-harbor/rest-client';

import { DATA_AUTH_REQUIRED_PROBLEM } from '../lib/chat-history-access';
import type { CredentialsPageServices } from '../pages/credentials/services';

const NOW = Date.now();
const soon = new Date(NOW + 20 * 60 * 1000).toISOString();
const later = new Date(NOW + 200 * 24 * 3600 * 1000).toISOString();

export const STAND_IN_CLAUDE_SHARED: CredentialHealthView = {
  id: 'cred-claude-shared',
  account: 'work@anthropic.com',
  agent: 'claude',
  kind: 'long-lived-issued-token',
  shared: true,
  executors: [
    {
      executor: null,
      urgency: 'none',
      health: 'healthy',
      expires_at: later,
      last_refresh: new Date(NOW - 3 * 24 * 3600 * 1000).toISOString(),
      mint_count: 4,
      reactive_unauthorized: false,
    },
  ],
};

export const STAND_IN_CODEX_ROTATING: CredentialHealthView = {
  id: 'cred-codex-rotating',
  account: 'personal',
  agent: 'codex',
  kind: 'rotating-token',
  shared: false,
  executors: [
    {
      executor: 'laptop-01',
      urgency: 'expiry-re-login',
      health: 'healthy',
      expires_at: soon,
      mint_count: 3,
      reactive_unauthorized: false,
    },
    {
      executor: 'ci-runner',
      urgency: 'reactive-invalidation',
      health: 'needs-attention',
      expires_at: later,
      mint_count: 2,
      reactive_unauthorized: true,
    },
  ],
};

export const STAND_IN_FACTORS: Record<string, CredentialFactorView[]> = {
  'cred-claude-shared': [
    { id: 'factor-1', kind: 'totp', autonomy: 'stored-factors', created_at: later },
  ],
};

export const STAND_IN_BROWSER_SESSIONS: Record<string, CredentialBrowserSessionView | null> = {
  'cred-codex-rotating': {
    origins: ['https://chatgpt.com'],
    migratability: 'migratable',
    cookie_count: 7,
  },
};

const CLAUDE_CAPABILITIES: LoginCapabilitiesResponse = {
  provider: 'claude',
  displayName: 'Claude',
  benefits: ['Claude Code'],
  keepSignedIn: { available: true, methods: ['totp', 'passkey'], default: 'totp' },
  issuedToken: { available: true, recommended: true, label: 'setup-token', lifetime: '~1 year' },
  defaultAutonomy: 'stored_factors',
};

export interface StandInCredentialsOptions {
  /** This window is not signed in to the daemon (`401 data-auth-required`). */
  signInRequired?: boolean;
  /** The credentials the daemon holds (default: the two above). */
  credentials?: CredentialHealthView[];
}

export function createStandInCredentialsServices(
  options: StandInCredentialsOptions = {},
): CredentialsPageServices {
  const credentials = options.credentials ?? [STAND_IN_CLAUDE_SHARED, STAND_IN_CODEX_ROTATING];
  const links = (id: string) => ({
    self: `/api/v1/login-requests/${id}`,
    transition: `/api/v1/login-requests/${id}/transition`,
  });
  const refreshed = (id: string, executor?: string) => ({
    id,
    ...(executor !== undefined ? { executor } : {}),
    urgency_before: 'expiry-re-login' as const,
    urgency_after: 'none' as const,
    last_refresh: new Date().toISOString(),
    state: 'refreshed',
  });
  return {
    api: {
      listCredentialHealth: async () => {
        if (options.signInRequired) {
          throw Object.assign(new Error('Sign in required'), {
            status: 401,
            apiError: { type: DATA_AUTH_REQUIRED_PROBLEM },
          });
        }
        return credentials;
      },
      listCredentialFactors: async id => STAND_IN_FACTORS[id] ?? [],
      getCredentialBrowserSession: async id => STAND_IN_BROWSER_SESSIONS[id] ?? null,
      refreshCredential: async (id, executor) => refreshed(id, executor),
      verifyCredential: async id => ({ id, ok: true, checked_at: new Date().toISOString() }),
      resetCredential: async id => ({ id, reset: true }),
      deleteCredentialHealth: async () => undefined,
      addCredentialFactor: async (_id, data) => ({
        id: 'factor-new',
        kind: data.kind,
        autonomy: data.autonomy ?? 'stored-factors',
        created_at: new Date().toISOString(),
      }),
      deleteCredentialFactor: async () => undefined,
      setCredentialBrowserSession: async id =>
        STAND_IN_BROWSER_SESSIONS[id] ?? {
          origins: [],
          migratability: 'migratable',
          cookie_count: 0,
        },
      getLoginProviders: async () => ({
        providers: [
          { provider: 'claude', displayName: 'Claude' },
          { provider: 'codex', displayName: 'Codex' },
        ],
      }),
      getLoginCapabilities: async provider => ({ ...CLAUDE_CAPABILITIES, provider }),
      createLoginRequest: async request => ({
        id: '1042',
        provider: request.provider,
        status: 'pending',
        links: links('1042'),
      }),
      getLoginSurface: async requestId => ({ requestId, kind: 'remote_view' }),
      getLoginRequest: async requestId => ({
        id: requestId,
        provider: 'claude',
        status: 'pending',
        profilePath: '~/.local/share/agent-browser-profiles/claude',
        createdAt: new Date().toISOString(),
        links: links(requestId),
      }),
      heartbeatLoginSurface: async () => undefined,
      listLoginRequests: async () => ({ items: [], total: 0 }),
      transitionLoginRequest: async (requestId, request) => ({
        id: requestId,
        status: request.status,
      }),
      getLoginEnrollment: async requestId => ({
        requestId,
        state: 'none',
        provider: 'claude',
        factors: [],
      }),
      createAccount: async request => ({
        label: request.label ?? 'new account',
        provider: request.provider,
        accountId: `${request.provider}:new`,
        method: 'api_key',
        credentialKind: 'api-key',
        probe: { status: 'unverified' },
        changed: true,
      }),
    },
    clipboard: { writeText: async () => undefined },
  };
}
