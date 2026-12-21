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

function page(
  capabilities: PlatformCapabilities,
  configure?: (vm: ReturnType<typeof createOnboardingPageVM>) => void,
) {
  const vm = createOnboardingPageVM(standInServices(createStandInOnboardingServices()), {
    navigate: () => undefined,
  });
  configure?.(vm);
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

/** A hosted deployment: the onboarding wizard with the non-mandatory Advanced settings trigger. */
export const Hosted: Story = { render: () => page(HOSTED_CAPABILITIES) };

/** Advanced settings dialog open in default collapsed "Import all" state. */
export const AdvancedSettingsCollapsed: Story = {
  render: () =>
    page(HOSTED_CAPABILITIES, vm => {
      vm.advancedSettings.open();
    }),
};

/** Advanced settings dialog expanded with all third-party agents checked. */
export const AdvancedSettingsExpandedAll: Story = {
  render: () =>
    page(HOSTED_CAPABILITIES, vm => {
      vm.advancedSettings.setExpanded(true);
      vm.advancedSettings.open();
    }),
};

/** Advanced settings dialog expanded with partial selection (indeterminate root checkbox). */
export const AdvancedSettingsPartial: Story = {
  render: () =>
    page(HOSTED_CAPABILITIES, vm => {
      vm.advancedSettings.toggleAgent('cursor');
      vm.advancedSettings.toggleAgent('windsurf');
      vm.advancedSettings.setExpanded(true);
      vm.advancedSettings.open();
    }),
};

/** Local mode: onboarding is a platform feature, so the page is the upgrade card. */
export const Local: Story = { render: () => page(LOCAL_CAPABILITIES) };
