/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Portal Credentials & Sessions page (Credential-Automation M13).
 *
 * Mounts the CredentialsManager against the M12 local-credentials REST API:
 * per-executor health/urgency/expiry (never plaintext), Refresh-now / Verify /
 * Rotate / Share / Delete / Use-reset, 2FA factor enrollment, and browser
 * session capture/migrate/re-login.
 */

import { Title } from '@solidjs/meta';
import { createEffect, createResource, createSignal, Show } from 'solid-js';
import type {
  CredentialHealthView,
  CredentialFactorView,
  CredentialBrowserSessionView,
} from '@agent-harbor/rest-client';

import { CredentialsManager } from '~/components/portal';
import { apiClient } from '~/lib/api';

export default function PortalCredentialsPage() {
  const [credentials, { refetch }] = createResource<CredentialHealthView[]>(async () => {
    try {
      return await apiClient.listCredentialHealth();
    } catch {
      return [];
    }
  });

  const [factors, setFactors] = createSignal<Record<string, CredentialFactorView[]>>({});
  const [sessions, setSessions] = createSignal<Record<string, CredentialBrowserSessionView | null>>(
    {},
  );
  const [error, setError] = createSignal<string | undefined>(undefined);

  const loadFactors = async (id: string) => {
    try {
      const list = await apiClient.listCredentialFactors(id);
      setFactors(prev => ({ ...prev, [id]: list }));
    } catch {
      /* metadata-only surface; ignore fetch errors */
    }
  };

  const loadSession = async (id: string) => {
    try {
      const session = await apiClient.getCredentialBrowserSession(id);
      setSessions(prev => ({ ...prev, [id]: session }));
    } catch {
      /* ignore */
    }
  };

  // Hydrate factors + sessions whenever the credential list resolves.
  createEffect(() => {
    for (const c of credentials() ?? []) {
      void loadFactors(c.id);
      void loadSession(c.id);
    }
  });

  const run = async (fn: () => Promise<unknown>) => {
    setError(undefined);
    try {
      await fn();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <>
      <Title>Credentials - Agent Harbor Portal</Title>
      <div class="space-y-6">
        <div>
          <h1 class="text-2xl font-bold text-heading">Credentials &amp; Sessions</h1>
          <p class="mt-1 text-sm text-secondary">
            Manage agent authentication: per-executor health, 2FA factors, and browser sessions.
          </p>
        </div>

        <Show when={error()}>
          <div
            class="rounded-lg border border-red-500/30 bg-red-500/10 px-4 py-2 text-xs text-red-300"
            data-testid="credentials-error"
          >
            {error()}
          </div>
        </Show>

        <Show when={credentials.state === 'ready' || credentials.state === 'refreshing'}>
          <CredentialsManager
            credentials={credentials() ?? []}
            factorsByCredential={factors()}
            browserSessionsByCredential={sessions()}
            onRefresh={(c, executor) =>
              run(async () => {
                await apiClient.refreshCredential(c.id, executor);
                await refetch();
              })
            }
            onVerify={c =>
              run(async () => {
                await apiClient.verifyCredential(c.id);
                await refetch();
              })
            }
            onRotate={c =>
              run(async () => {
                await apiClient.refreshCredential(c.id);
                await refetch();
              })
            }
            onShare={() => {
              /* Sharing is a fleet-wide operation surfaced elsewhere (M8c). */
            }}
            onDelete={c =>
              run(async () => {
                await apiClient.deleteCredentialHealth(c.id);
                await refetch();
              })
            }
            onUseReset={c =>
              run(async () => {
                await apiClient.resetCredential(c.id);
                await refetch();
              })
            }
            onEnrollFactor={(c, kind, autonomy) =>
              run(async () => {
                await apiClient.addCredentialFactor(c.id, { kind, autonomy });
                await loadFactors(c.id);
              })
            }
            onDeleteFactor={(c, factorId) =>
              run(async () => {
                await apiClient.deleteCredentialFactor(c.id, factorId);
                await loadFactors(c.id);
              })
            }
            onCaptureSession={c =>
              run(async () => {
                await apiClient.setCredentialBrowserSession(c.id, {});
                await loadSession(c.id);
              })
            }
            onMigrateSession={c =>
              run(async () => {
                await apiClient.setCredentialBrowserSession(c.id, {});
                await loadSession(c.id);
              })
            }
            onReLoginSession={c =>
              run(async () => {
                await apiClient.refreshCredential(c.id);
                await refetch();
              })
            }
          />
        </Show>
      </div>
    </>
  );
}
