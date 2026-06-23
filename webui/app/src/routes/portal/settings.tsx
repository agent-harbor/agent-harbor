/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Organization Settings Page (thin route shell, M13).
 *
 * Gates on the `teams` platform capability (UpgradeCTA in local/non-platform
 * mode) and, in commercial mode, renders the real `OrgSettingsPage` from the
 * platform submodule via the `@agent-harbor/platform-contract/settings` seam.
 * The shell injects the `apiClient` and the org id resolved from the platform
 * context; all settings logic (load, name/logo/defaults edit, the type-to-
 * confirm deletion SAGA + its cutover/retained/failure/completion status) lives
 * in the commercial component + its viewmodel.
 *
 * This mirrors the M5 team / M11 executors route-shell idiom exactly. The org
 * context comes from `/api/v1/user/me` (PlatformContext); until a user has
 * joined an org the page shows a short "no organization" notice rather than
 * calling the API with an empty org id.
 */

import { Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { OrgSettingsPage } from '@agent-harbor/platform-contract/settings';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import { usePlatform } from '~/contexts/PlatformContext';

function SettingsContent() {
  const { user } = usePlatform();
  const orgId = () => user()?.orgId ?? '';

  return (
    <Show
      when={orgId()}
      fallback={
        <div class="mx-auto max-w-3xl px-4 py-8">
          <h1 class="font-mono text-2xl font-bold text-primary">Organization Settings</h1>
          <p class="mt-4 font-mono text-sm text-secondary">
            You are not part of an organization yet.
          </p>
        </div>
      }
    >
      <OrgSettingsPage api={apiClient} orgId={orgId()} />
    </Show>
  );
}

export default function SettingsRoute() {
  return (
    <>
      <Title>Organization Settings - Agent Harbor</Title>
      <PlatformOnly feature="teams" featureLabel="Organization Settings">
        <SettingsContent />
      </PlatformOnly>
    </>
  );
}
