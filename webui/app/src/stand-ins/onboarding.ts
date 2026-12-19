/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in services for the onboarding page (WTA-AREQ10): creating the
 * organization answers it with the chosen plan (or refuses, when the slug
 * is taken); inviting answers how many were invited. `created` and `invited`
 * record the calls.
 */

import type { SessionImportSelection } from '../components/onboarding/session-import-settings';
import type { OnboardingPageServices } from '../pages/onboarding/services';

export interface StandInOnboarding extends OnboardingPageServices {
  created: Array<{ name: string; slug: string; plan?: string }>;
  invited: Array<{ email: string; role: string }>;
  completedImports: SessionImportSelection[];
}

export function createStandInOnboardingServices(
  options: { slugTaken?: boolean } = {},
): StandInOnboarding {
  const created: StandInOnboarding['created'] = [];
  const invited: StandInOnboarding['invited'] = [];
  const completedImports: StandInOnboarding['completedImports'] = [];
  return {
    created,
    invited,
    completedImports,
    completeOnboarding: async selection => {
      completedImports.push({ enabled: selection.enabled, agents: [...selection.agents] });
    },
    api: {
      createOrg: async data => {
        if (options.slugTaken) throw new Error(`The slug '${data.slug}' is taken`);
        created.push(data);
        return {
          id: 'org-stand-in',
          name: data.name,
          slug: data.slug,
          plan: data.plan ?? 'free',
          createdAt: '2026-11-24T10:00:00Z',
        };
      },
      inviteMembers: async (_orgId, data) => {
        invited.push(...data.invitations);
        return { message: `Invited ${data.invitations.length}` };
      },
    },
  };
}
