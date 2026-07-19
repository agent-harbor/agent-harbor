/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Managed Executors Page (thin route shell, M11).
 *
 * Gates on the `managedExecutors` platform capability (UpgradeCTA in
 * local/non-platform mode) and, in commercial mode, renders the real
 * `ExecutorsPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/executors` seam. The shell injects the
 * `apiClient` and the org id resolved from the platform context; all executor
 * logic (parallel load, active/history partitioning, provision/start/stop/
 * terminate, live uptime + per-second cost) lives in the commercial component +
 * its viewmodel.
 *
 * This mirrors the M8 billing route-shell idiom exactly; the only difference is
 * the gated capability (`managedExecutors`) and the absence of a Stripe loader.
 */

import { Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { ExecutorsPage } from '@agent-harbor/platform-contract/executors';
import { apiClient } from '~/lib/api';
import { UpgradeCTA } from '~/components/platform/UpgradeCTA';
import { usePlatform } from '~/contexts/PlatformContext';

function ExecutorsContent() {
  const { user, capabilities } = usePlatform();
  const orgId = () => user()?.orgId ?? '';

  return (
    <Show
      when={orgId()}
      fallback={
        <div class="mx-auto max-w-5xl px-4 py-8">
          <h1 class="font-mono text-2xl font-bold text-primary">Managed Executors</h1>
          <p class="mt-4 font-mono text-sm text-secondary">
            You are not part of an organization yet.
          </p>
        </div>
      }
    >
      <ExecutorsPage
        api={apiClient}
        orgId={orgId()}
        managedExecutorsEnabled={capabilities().managedExecutors}
        byoExecutorsEnabled={capabilities().byoExecutors === true}
      />
    </Show>
  );
}

export default function ExecutorsRoute() {
  const { capabilities } = usePlatform();
  return (
    <>
      <Title>Executors - Agent Harbor</Title>
      <Show
        when={capabilities().byoExecutors === true || capabilities().managedExecutors === true}
        fallback={<UpgradeCTA featureLabel="Executors" />}
      >
        <ExecutorsContent />
      </Show>
    </>
  );
}
