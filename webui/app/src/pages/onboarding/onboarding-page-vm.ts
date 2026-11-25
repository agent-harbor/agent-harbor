/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The onboarding page's ViewModel (WTA-AREQ4): what the platform's wizard is
 * handed. The wizard's own state machine (Create Organization, Choose Plan,
 * Invite Team) lives with the commercial component and its ViewModel behind
 * the `@agent-harbor/platform-contract/onboarding` seam; this page supplies
 * its organization calls, the route's navigation and where a finished
 * onboarding lands.
 */

import type { OnboardingWizardProps } from '@agent-harbor/platform-contract/onboarding';

import type { OnboardingPageServices } from './services';

/**
 * Where a finished onboarding lands: the theme step, then the portal (the
 * hosted app's onboarding subset, specs/User-Onboarding.md § Automatic
 * Desktop App & WebUI Trigger; Themes.md THM-9). The step goes straight on
 * when the account already has a theme.
 */
export const ONBOARDING_SUCCESS_PATH = '/welcome?next=/portal';

export type OnboardingPageVM = Required<OnboardingWizardProps>;

export function createOnboardingPageVM(
  services: OnboardingPageServices,
  options: { navigate: OnboardingWizardProps['navigate'] },
): OnboardingPageVM {
  return {
    api: services.api,
    navigate: options.navigate,
    successPath: ONBOARDING_SUCCESS_PATH,
  };
}
