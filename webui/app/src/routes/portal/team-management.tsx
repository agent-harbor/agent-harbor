/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * First-class TEAM MANAGEMENT page route (thin shell, Org-Team OT7).
 *
 * Gates on the `teams` platform capability: in local / OSS mode the
 * `PlatformOnly` guard renders the UpgradeCTA stub, and in a platform deployment
 * it renders the real `TeamManagementPage` from the platform submodule via the
 * `@agent-harbor/platform-contract/team` seam. The shell injects the `apiClient`
 * and the org id resolved from the platform context; all team logic (create /
 * rename / delete teams, member roster + team-role assignment) lives in the
 * commercial component + its `team-management-vm` viewmodel.
 *
 * This is the twin of the CFG5 `org-config` route-shell for the first-class
 * `teams` entity — NOT the M5 `team` route (which manages the `org_members`
 * roster). The org context comes from `/api/v1/user/me` (PlatformContext); until
 * a user has joined an org the page shows a short "no organization" notice rather
 * than calling the API with an empty org id.
 */

import { Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { TeamManagementPage } from '@agent-harbor/platform-contract/team';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import { usePlatform } from '~/contexts/PlatformContext';

function TeamManagementContent() {
  const { user } = usePlatform();
  const orgId = () => user()?.orgId ?? '';

  return (
    <Show
      when={orgId()}
      fallback={
        <div class="mx-auto max-w-3xl px-4 py-8">
          <h1 class="font-mono text-2xl font-bold text-primary">Teams</h1>
          <p class="mt-4 font-mono text-sm text-secondary">
            You are not part of an organization yet.
          </p>
        </div>
      }
    >
      <TeamManagementPage api={apiClient} orgId={orgId()} />
    </Show>
  );
}

export default function TeamManagementRoute() {
  return (
    <>
      <Title>Teams - Agent Harbor</Title>
      <PlatformOnly feature="teams" featureLabel="Teams">
        <TeamManagementContent />
      </PlatformOnly>
    </>
  );
}
