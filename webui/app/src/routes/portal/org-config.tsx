/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Org/People/Grants configuration editor route (thin shell, Configuration-System
 * Reform CFG5).
 *
 * Gates on the `orgAccess` platform capability: in local / OSS mode the
 * `PlatformOnly` guard renders the UpgradeCTA stub, and in a platform deployment
 * it renders the real `OrgConfigEditorPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/settings` seam. The shell injects the
 * `apiClient` and the org id resolved from the platform context; all editor logic
 * (load, roles/people/grants edit, optimistic-concurrency save) lives in the
 * commercial component + its viewmodel.
 *
 * Mirrors the M13 settings route-shell idiom exactly. The org context comes from
 * `/api/v1/user/me` (PlatformContext); until a user has joined an org the page
 * shows a short "no organization" notice rather than calling the API with an
 * empty org id.
 */

import { Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { OrgConfigEditorPage } from '@agent-harbor/platform-contract/settings';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import { usePlatform } from '~/contexts/PlatformContext';

function OrgConfigContent() {
  const { user } = usePlatform();
  const orgId = () => user()?.orgId ?? '';

  return (
    <Show
      when={orgId()}
      fallback={
        <div class="mx-auto max-w-3xl px-4 py-8">
          <h1 class="font-mono text-2xl font-bold text-primary">Organization &amp; People</h1>
          <p class="mt-4 font-mono text-sm text-secondary">
            You are not part of an organization yet.
          </p>
        </div>
      }
    >
      <OrgConfigEditorPage api={apiClient} orgId={orgId()} />
    </Show>
  );
}

export default function OrgConfigRoute() {
  return (
    <>
      <Title>Organization &amp; People - Agent Harbor</Title>
      <PlatformOnly feature="orgAccess" featureLabel="Organization & People">
        <OrgConfigContent />
      </PlatformOnly>
    </>
  );
}
