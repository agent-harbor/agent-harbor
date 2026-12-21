/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The onboarding page: the multi-step wizard shown after first sign-up when
 * the user has no organization (Create Organization, Choose Plan, Invite
 * Team, optional). It needs the platform's `auth` capability; in local or
 * open-source mode the page is the upgrade card. The wizard is the platform
 * submodule's, through the `@agent-harbor/platform-contract/onboarding`
 * seam (without the submodule, the contract's notice).
 */

import { Show, type JSX } from 'solid-js';
import { OnboardingWizard } from '@agent-harbor/platform-contract/onboarding';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import {
  AdvancedSettingsButton,
  AdvancedSettingsDialog,
} from '../../components/onboarding/AdvancedSettingsDialog';
import { PlatformOnly } from '../../components/platform/PlatformOnly';
import type { OnboardingPageVM } from './onboarding-page-vm';

export function OnboardingPageView(props: { vm: OnboardingPageVM }): JSX.Element {
  return (
    <PlatformOnly feature="auth" featureLabel={format(t`Onboarding`)}>
      <div class="relative min-h-screen" data-testid="onboarding-wizard-shell">
        <div class="fixed top-4 right-4 z-40">
          <AdvancedSettingsButton vm={props.vm.advancedSettings} />
        </div>
        <Show when={props.vm.completionError()}>
          {message => (
            <div
              role="alert"
              data-testid="onboarding-completion-error"
              class="fixed top-4 left-1/2 z-40 w-full max-w-lg -translate-x-1/2 rounded-md border border-status-error/50 bg-status-error-bg px-4 py-3 text-sm text-status-error-text shadow-md"
            >
              {message()}
            </div>
          )}
        </Show>
        <OnboardingWizard
          api={props.vm.api}
          navigate={props.vm.navigate}
          successPath={props.vm.successPath}
        />
        <AdvancedSettingsDialog vm={props.vm.advancedSettings} />
      </div>
    </PlatformOnly>
  );
}
