/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Onboarding page tests: the production page View over its ViewModel and the
 * stand-in organization calls. Real: the page View, `PlatformOnly`, the
 * upgrade card and the `@agent-harbor/platform-contract/onboarding` seam as
 * this checkout resolves it (the contract's notice without the platform
 * submodule). The wizard's own steps are the platform submodule's and are
 * tested there.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';
import { generateSlug } from '@agent-harbor/platform-contract/viewmodel/onboarding-vm';

import { FixedPlatformProvider, type PlatformCapabilities } from '../../contexts/PlatformContext';
import { OnboardingPageView } from '../../pages/onboarding/OnboardingPageView';
import {
  ONBOARDING_SUCCESS_PATH,
  createOnboardingPageVM,
} from '../../pages/onboarding/onboarding-page-vm';
import { HOSTED_CAPABILITIES, LOCAL_CAPABILITIES } from '../../stand-ins/capabilities';
import { createStandInOnboardingServices } from '../../stand-ins/onboarding';

afterEach(cleanup);

function renderPage(capabilities: PlatformCapabilities) {
  const navigated: string[] = [];
  const services = createStandInOnboardingServices();
  const vm = createOnboardingPageVM(services, { navigate: path => navigated.push(path) });
  render(() => (
    <FixedPlatformProvider capabilities={capabilities}>
      <OnboardingPageView vm={vm} />
    </FixedPlatformProvider>
  ));
  return { vm, services, navigated };
}

describe('Onboarding page', () => {
  it('hands the wizard its organization calls, the navigation and the portal as the landing', () => {
    const { vm, services } = renderPage(HOSTED_CAPABILITIES);
    expect(vm.api).toBe(services.api);
    expect(vm.successPath).toBe(ONBOARDING_SUCCESS_PATH);
    expect(ONBOARDING_SUCCESS_PATH).toBe('/welcome?next=/portal');
    // With the platform's auth capability the wizard renders, not the upgrade card.
    expect(screen.queryByTestId('platform-feature-unavailable')).toBeNull();
  });

  it('is the upgrade card in local mode', () => {
    renderPage(LOCAL_CAPABILITIES);
    expect(screen.getByTestId('platform-feature-unavailable')).toBeInTheDocument();
  });

  it('auto-generates slug from organization name', () => {
    expect(generateSlug('Acme Corp')).toBe('acme-corp');
    expect(generateSlug('My App 2.0!')).toBe('my-app-20');
    expect(generateSlug('Hello World')).toBe('hello-world');
    expect(generateSlug('')).toBe('');
  });
});
