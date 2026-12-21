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

import { createSignal } from 'solid-js';
import type { OnboardingWizardProps } from '@agent-harbor/platform-contract/onboarding';
import { format, t } from '@agent-harbor/webui-shared/l10n';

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
  /** Error surfaced when `POST /api/onboard/complete` rejects (e.g. HTTP 400). */
  completionError: () => string | null;
  /** Clear any surfaced completion error. */
  clearCompletionError: () => void;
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
  let userTouchedSettings = false;
  const [completionError, setCompletionError] = createSignal<string | null>(null);
  const advancedSettings = createOnboardingAdvancedSettingsVM({
    onSelectionChange: () => {
      userTouchedSettings = true;
      setCompletionError(null);
    },
  });
  let completionPromise: Promise<void> | null = null;

  if (services.loadSessionImportStatus) {
    void Promise.resolve(services.loadSessionImportStatus())
      .then(status => {
        if (!status || userTouchedSettings) return;
        advancedSettings.applySelection(status);
      })
      .catch(() => undefined);
  }

  const completeOnboarding = (): Promise<void> => {
    if (!completionPromise) {
      setCompletionError(null);
      const pending = Promise.resolve(services.completeOnboarding?.(advancedSettings.selection()));
      completionPromise = pending.catch((err: unknown) => {
        completionPromise = null;
        const message = err instanceof Error ? err.message : String(err);
        setCompletionError(message || format(t`Failed to complete onboarding`));
        throw err;
      });
    }
    return completionPromise;
  };

  const navigate: OnboardingWizardProps['navigate'] = (path, opts) => {
    if (path === ONBOARDING_SUCCESS_PATH && services.completeOnboarding) {
      void completeOnboarding()
        .then(() => {
          options.navigate(path, opts);
        })
        .catch(() => {
          // Error is already recorded in `completionError`; stay on the wizard instead of navigating.
        });
      return;
    }
    options.navigate(path, opts);
  };

  return {
    api: services.api,
    navigate,
    successPath: ONBOARDING_SUCCESS_PATH,
    advancedSettings,
    completionError,
    clearCompletionError: () => setCompletionError(null),
    completeOnboarding,
  };
}
