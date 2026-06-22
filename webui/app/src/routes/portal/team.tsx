/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Team Management Page (thin route shell, M5).
 *
 * Gates on the `teams` platform capability (UpgradeCTA in local/non-platform
 * mode) and, in commercial mode, renders the real `TeamPage` from the platform
 * submodule via the `@agent-harbor/platform-contract/team` seam. The shell
 * injects the `apiClient` and the org context (org id + the acting user's
 * id/role) resolved from the platform context; all team logic (member list load,
 * role-change + remove confirmations, invite modal, seat-limit gating) lives in
 * the commercial component + its viewmodel.
 *
 * The org context comes from `/api/v1/user/me` (PlatformContext), which the
 * backend authors from `org_members` per request. Until a user has joined an org
 * the page shows a short "no organization" notice rather than calling the API
 * with an empty org id.
 */

import { Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { TeamPage } from '@agent-harbor/platform-contract/team';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import { usePlatform } from '~/contexts/PlatformContext';

function TeamContent() {
  const { user } = usePlatform();
  const orgId = () => user()?.orgId ?? '';
  const currentUserId = () => user()?.id ?? '';
  const currentUserRole = () => user()?.orgRole ?? 'viewer';
  // The plan seat entitlement is surfaced on the user payload alongside the org
  // binding; null/absent means an unlimited plan.
  const seatLimit = () => {
    const limit = user()?.orgSeatLimit;
    return typeof limit === 'number' ? limit : null;
  };

  return (
    <Show
      when={orgId()}
      fallback={
        <div class="mx-auto max-w-5xl px-4 py-8">
          <h1 class="font-mono text-2xl font-bold text-primary">Team Management</h1>
          <p class="mt-4 font-mono text-sm text-secondary">
            You are not part of an organization yet.
          </p>
        </div>
      }
    >
      <TeamPage
        api={apiClient}
        orgId={orgId()}
        currentUserId={currentUserId()}
        currentUserRole={currentUserRole()}
        seatLimit={seatLimit()}
      />
    </Show>
  );
}

export default function TeamRoute() {
  return (
    <>
      <Title>Team Management - Agent Harbor</Title>
      <PlatformOnly feature="teams" featureLabel="Team Management">
        <TeamContent />
      </PlatformOnly>
    </>
  );
}
