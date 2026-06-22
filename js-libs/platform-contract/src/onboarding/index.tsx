/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Open-source fallback for the commercial onboarding wizard component.
 *
 * Onboarding (create org → choose plan → invite team) is a platform
 * (commercial) feature. The open-dashboard route shell renders this wizard ONLY
 * when the platform `auth`/`teams` capability is enabled (`PlatformOnly`); in
 * local/OSS mode the shell shows the UpgradeCTA instead and this component is
 * never mounted. It exists purely to keep the
 * `@agent-harbor/platform-contract/onboarding` import seam resolvable when the
 * private `platform/` submodule is absent (so the dashboard builds in the ABSENT
 * matrix configuration).
 *
 * It is a genuine, non-throwing component: if it ever did render, it shows a
 * clear "available on Agent Harbor Cloud" notice rather than crashing. When the
 * submodule IS present, the bundler aliases this subpath to the real
 * implementation in `platform/src/onboarding/`.
 */

import type { JSX } from 'solid-js';

/** A structural slice of the rest-client used by the real onboarding wizard. */
export interface OnboardingApi {
  createOrg(data: {
    name: string;
    slug: string;
    plan?: string;
  }): Promise<{ id: string; name: string; slug: string; plan: string; createdAt: string }>;
  inviteMembers(
    orgId: string,
    data: { invitations: Array<{ email: string; role: string }> },
  ): Promise<{ message: string }>;
}

/** Mirrors the commercial `OnboardingWizardProps` so the seam is type-compatible. */
export interface OnboardingWizardProps {
  api: OnboardingApi;
  navigate: (path: string, opts?: { replace?: boolean }) => void;
  successPath?: string;
}

export function OnboardingWizard(_props: OnboardingWizardProps): JSX.Element {
  return (
    <div class="flex min-h-screen items-center justify-center bg-surface-page px-4">
      <div class="w-full max-w-md rounded-lg border border-bdr bg-surface-card p-8 text-center">
        <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
        <p class="mt-4 text-sm text-secondary">
          Organization onboarding is available on Agent Harbor Cloud.
        </p>
      </div>
    </div>
  );
}
