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

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { generateSlug } from '@agent-harbor/platform-contract/viewmodel/onboarding-vm';

import {
  THIRD_PARTY_SESSION_IMPORT_AGENTS,
  defaultSessionImportSelection,
} from '../../components/onboarding/session-import-settings';
import { FixedPlatformProvider, type PlatformCapabilities } from '../../contexts/PlatformContext';
import { OnboardingPageView } from '../../pages/onboarding/OnboardingPageView';
import { createLiveOnboardingPageServices } from '../../pages/onboarding/live-services';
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
    // Non-mandatory Advanced settings button is present and defaults to "Import all".
    expect(screen.getByTestId('onboarding-advanced-settings-button')).toBeInTheDocument();
    expect(vm.advancedSettings.parentCheckState()).toBe('all');
    expect(vm.advancedSettings.selection()).toEqual({
      enabled: true,
      agents: THIRD_PARTY_SESSION_IMPORT_AGENTS.map(a => a.id),
    });
  });

  it('shows the non-mandatory Advanced settings button on every step and completes without opening it', async () => {
    const { services, navigated } = renderPage(HOSTED_CAPABILITIES);

    // Step 1: Create Organization — Advanced settings button visible
    const orgInput = screen.getByLabelText('Organization Name');
    expect(screen.getByTestId('onboarding-advanced-settings-button')).toBeInTheDocument();
    fireEvent.input(orgInput, { target: { value: 'Acme Labs' } });
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));

    // Step 2: Choose Plan — Advanced settings button still visible
    expect(screen.getByTestId('onboarding-advanced-settings-button')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));

    // Step 3: Invite Team — Advanced settings button still visible
    expect(screen.getByTestId('onboarding-advanced-settings-button')).toBeInTheDocument();
    expect(screen.queryByTestId('onboarding-advanced-settings-dialog')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Finish' }));

    await waitFor(() => {
      expect(services.completedImports).toHaveLength(1);
    });
    expect(services.completedImports[0]).toEqual({
      enabled: true,
      agents: THIRD_PARTY_SESSION_IMPORT_AGENTS.map(a => a.id),
    });
    await waitFor(() => {
      expect(navigated).toEqual([ONBOARDING_SUCCESS_PATH]);
    });
  });

  it('completes onboarding without ever opening Advanced settings and passes the "Import all" default', async () => {
    const { vm, services, navigated } = renderPage(HOSTED_CAPABILITIES);

    // User never opens Advanced settings; onboarding finishes and navigates to successPath.
    expect(screen.queryByTestId('onboarding-advanced-settings-dialog')).toBeNull();
    vm.navigate(ONBOARDING_SUCCESS_PATH, { replace: true });

    await waitFor(() => {
      expect(services.completedImports).toHaveLength(1);
    });
    expect(services.completedImports[0]).toEqual({
      enabled: true,
      agents: THIRD_PARTY_SESSION_IMPORT_AGENTS.map(a => a.id),
    });
    await waitFor(() => {
      expect(navigated).toEqual([ONBOARDING_SUCCESS_PATH]);
    });
  });

  it('passes customized third-party session import selections on completion', async () => {
    const { vm, services } = renderPage(HOSTED_CAPABILITIES);

    // Open Advanced settings, expand tree, uncheck all, then select only Claude Code + Codex
    fireEvent.click(screen.getByTestId('onboarding-advanced-settings-button'));
    fireEvent.click(screen.getByTestId('session-import-tree-toggle'));
    fireEvent.click(screen.getByTestId('session-import-select-all'));
    fireEvent.click(screen.getByTestId('session-import-agent-claude-code'));
    fireEvent.click(screen.getByTestId('session-import-agent-codex'));
    fireEvent.click(screen.getByTestId('advanced-settings-done'));

    vm.navigate(ONBOARDING_SUCCESS_PATH, { replace: true });
    await waitFor(() => {
      expect(services.completedImports).toHaveLength(1);
    });
    expect(services.completedImports[0]).toEqual({
      enabled: true,
      agents: ['claude-code', 'codex'],
    });
  });

  it('preserves customized Advanced settings across wizard steps and dialog close/reopen', async () => {
    const { services } = renderPage(HOSTED_CAPABILITIES);
    const orgInput = screen.getByLabelText('Organization Name');

    // Step 1: open Advanced settings, uncheck Cursor, close dialog
    fireEvent.click(screen.getByTestId('onboarding-advanced-settings-button'));
    fireEvent.click(screen.getByTestId('session-import-tree-toggle'));
    fireEvent.click(screen.getByTestId('session-import-agent-cursor'));
    fireEvent.click(screen.getByTestId('advanced-settings-done'));
    expect(screen.queryByTestId('onboarding-advanced-settings-dialog')).toBeNull();
    expect(screen.getByTestId('onboarding-advanced-settings-customized-dot')).toBeInTheDocument();

    fireEvent.input(orgInput, { target: { value: 'Harbor Co' } });
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));

    // Step 2: reopen Advanced settings and verify partial/indeterminate state is preserved
    fireEvent.click(screen.getByTestId('onboarding-advanced-settings-button'));
    const parent = screen.getByTestId('session-import-select-all') as HTMLInputElement;
    expect(parent.indeterminate).toBe(true);
    expect(parent.getAttribute('aria-checked')).toBe('mixed');
    expect((screen.getByTestId('session-import-agent-cursor') as HTMLInputElement).checked).toBe(
      false,
    );
    fireEvent.click(screen.getByTestId('advanced-settings-done'));

    // Step 2 -> Step 3 -> Finish
    fireEvent.click(screen.getByRole('button', { name: 'Next' }));
    expect(screen.getByTestId('onboarding-advanced-settings-customized-dot')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Finish' }));

    await waitFor(() => {
      expect(services.completedImports).toHaveLength(1);
    });
    expect(services.completedImports[0]?.enabled).toBe(true);
    expect(services.completedImports[0]?.agents).not.toContain('cursor');
    expect(services.completedImports[0]?.agents).toContain('claude-code');
  });

  it('does not transition to success and surfaces an error when /api/onboard/complete returns 400', async () => {
    const fetchSpy = vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(
      new Response(JSON.stringify({ error: 'unsupported third-party session import agent' }), {
        status: 400,
        headers: { 'Content-Type': 'application/json' },
      }),
    );

    try {
      const liveServices = createLiveOnboardingPageServices();
      const completeOnboarding = liveServices.completeOnboarding;
      expect(completeOnboarding).toBeDefined();
      const navigated: string[] = [];
      const standIn = createStandInOnboardingServices();
      const vm = createOnboardingPageVM(
        {
          api: standIn.api,
          completeOnboarding: completeOnboarding!,
        },
        { navigate: path => navigated.push(path) },
      );

      render(() => (
        <FixedPlatformProvider capabilities={HOSTED_CAPABILITIES}>
          <OnboardingPageView vm={vm} />
        </FixedPlatformProvider>
      ));

      vm.navigate(ONBOARDING_SUCCESS_PATH, { replace: true });

      await waitFor(() => {
        expect(screen.getByTestId('onboarding-completion-error')).toBeInTheDocument();
      });
      expect(screen.getByTestId('onboarding-completion-error')).toHaveTextContent(
        'unsupported third-party session import agent',
      );
      expect(navigated).toEqual([]);
      expect(vm.completionError()).toContain('400');

      // Live service rejects directly on HTTP 400 as well
      fetchSpy.mockResolvedValueOnce(
        new Response(JSON.stringify({ error: 'invalid agent' }), {
          status: 400,
          headers: { 'Content-Type': 'application/json' },
        }),
      );
      await expect(
        liveServices.completeOnboarding?.(defaultSessionImportSelection()),
      ).rejects.toThrow(/400.*invalid agent/);
    } finally {
      fetchSpy.mockRestore();
    }
  });

  it('hydrates supported_agents from loadSessionImportStatus without overwriting user edits', async () => {
    const navigated: string[] = [];
    const base = createStandInOnboardingServices();
    const vm = createOnboardingPageVM(
      {
        ...base,
        loadSessionImportStatus: async () => ({
          enabled: true,
          agents: ['claude-code', 'codex'],
          supported_agents: [
            { id: 'claude-code', display_name: 'Claude Code' },
            { id: 'codex', display_name: 'Codex' },
            { id: 'gemini', display_name: 'Gemini CLI' },
          ],
        }),
      },
      { navigate: path => navigated.push(path) },
    );

    await waitFor(() => {
      expect(vm.advancedSettings.totalCount()).toBe(3);
    });
    expect(vm.advancedSettings.parentCheckState()).toBe('some');
    expect(vm.advancedSettings.selection()).toEqual({
      enabled: true,
      agents: ['claude-code', 'codex'],
    });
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
