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

import {
  createOnboardingAdvancedSettingsVM,
  type OnboardingAdvancedSettingsVM,
} from '../../components/onboarding/session-import-settings';
import type { OnboardingPageServices } from './services';

/**
 * Where a finished onboarding lands: the theme step, then the portal (the
 * hosted app's onboarding subset, specs/User-Onboarding.md § Automatic
 * Desktop App & WebUI Trigger; Themes.md THM-9). The step goes straight on
 * when the account already has a theme.
 */
export const ONBOARDING_SUCCESS_PATH = '/welcome?next=/portal';

export interface OnboardingPageVM extends Required<OnboardingWizardProps> {
  /** Non-mandatory Advanced settings modal & third-party session import tree state. */
  advancedSettings: OnboardingAdvancedSettingsVM;
  /**
   * Persist onboarding completion with the current third-party session import
   * selection (defaults to `"Import all"` if Advanced settings was never opened).
   */
  completeOnboarding: () => Promise<void>;
}

export function createOnboardingPageVM(
  services: OnboardingPageServices,
  options: { navigate: OnboardingWizardProps['navigate'] },
): OnboardingPageVM {
  const advancedSettings = createOnboardingAdvancedSettingsVM();
  let completionPromise: Promise<void> | null = null;

  const completeOnboarding = (): Promise<void> => {
    if (!completionPromise) {
      completionPromise = Promise.resolve(
        services.completeOnboarding?.(advancedSettings.selection()),
      ).catch(() => undefined);
    }
    return completionPromise;
  };

  const navigate: OnboardingWizardProps['navigate'] = (path, opts) => {
    if (path === ONBOARDING_SUCCESS_PATH) {
      void completeOnboarding();
    }
    options.navigate(path, opts);
  };

  return {
    api: services.api,
    navigate,
    successPath: ONBOARDING_SUCCESS_PATH,
    advancedSettings,
    completeOnboarding,
  };
}
