/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Onboarding Page (thin route shell).
 *
 * Supplies the page's services (the organization calls) and the router's
 * navigate; the page is pages/onboarding/OnboardingPageView, which gates on
 * the `auth` platform capability and renders the platform's
 * `OnboardingWizard` through the `@agent-harbor/platform-contract/onboarding`
 * seam. The platform submodule's stories import this module's default
 * export.
 */

import { Title } from '@solidjs/meta';
import { useNavigate } from '@solidjs/router';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { OnboardingPageView } from '~/pages/onboarding/OnboardingPageView';
import { createOnboardingPageVM } from '~/pages/onboarding/onboarding-page-vm';
import { useOnboardingPageServices } from '~/pages/onboarding/services-context';

export default function OnboardingRoute() {
  const navigate = useNavigate();
  const vm = createOnboardingPageVM(useOnboardingPageServices(), {
    navigate: (path, options) => navigate(path, options),
  });
  return (
    <>
      <Title>
        {format(
          t({
            comment: 'The browser tab title of the onboarding page.',
          })`Get Started - Agent Harbor`,
        )}
      </Title>
      <OnboardingPageView vm={vm} />
    </>
  );
}
