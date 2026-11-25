/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Onboarding page stories (WTA-AREQ5): the production OnboardingPageView over
 * createOnboardingPageVM and the stand-in organization calls
 * (`stand-ins/onboarding.ts`). On a hosted deployment the page is the
 * platform's wizard (in a checkout without the platform submodule, the
 * contract's notice); in local mode it is the upgrade card.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { FixedPlatformProvider, type PlatformCapabilities } from '../../contexts/PlatformContext';
import { OnboardingPageView } from '../../pages/onboarding/OnboardingPageView';
import { createOnboardingPageVM } from '../../pages/onboarding/onboarding-page-vm';
import { HOSTED_CAPABILITIES, LOCAL_CAPABILITIES, standInServices } from '../../stand-ins';
import { createStandInOnboardingServices } from '../../stand-ins/onboarding';
import { StorybookProviders } from '../MockProviders';

function page(capabilities: PlatformCapabilities) {
  const vm = createOnboardingPageVM(standInServices(createStandInOnboardingServices()), {
    navigate: () => undefined,
  });
  return (
    <StorybookProviders>
      <FixedPlatformProvider capabilities={capabilities}>
        <OnboardingPageView vm={vm} />
      </FixedPlatformProvider>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Onboarding',
  component: OnboardingPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof OnboardingPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** A hosted deployment: the onboarding wizard. */
export const Hosted: Story = { render: () => page(HOSTED_CAPABILITIES) };

/** Local mode: onboarding is a platform feature, so the page is the upgrade card. */
export const Local: Story = { render: () => page(LOCAL_CAPABILITIES) };
