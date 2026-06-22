/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Onboarding Page (thin route shell).
 *
 * Gates on the `auth` platform capability (UpgradeCTA in local/non-platform
 * mode) and, in commercial mode, renders the real `OnboardingWizard` from the
 * platform submodule via the `@agent-harbor/platform-contract/onboarding` seam.
 * The shell injects the apiClient and the router navigate; all wizard logic
 * (step state machine, validation, create-org → invite-team submission) lives in
 * the commercial component + its viewmodel.
 *
 * Multi-step wizard shown after first sign-up when the user has no organization:
 * Create Organization → Choose Plan → Invite Team (optional).
 */

import { Title } from '@solidjs/meta';
import { useNavigate } from '@solidjs/router';
import { OnboardingWizard } from '@agent-harbor/platform-contract/onboarding';
import { apiClient } from '~/lib/api';
import { PlatformOnly } from '~/components/platform/PlatformOnly';

function OnboardingFlow() {
  const navigate = useNavigate();
  return <OnboardingWizard api={apiClient} navigate={navigate} successPath="/portal" />;
}

export default function OnboardingRoute() {
  return (
    <>
      <Title>Get Started - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Onboarding">
        <OnboardingFlow />
      </PlatformOnly>
    </>
  );
}
