/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { render } from 'solid-js/web';
import { createSignal, Show, onMount } from 'solid-js';
import type {
  BrowserProfileBody,
  WizardState,
  OnboardingStatus,
} from '../../main/onboarding-wizard/wizard-state';
import { stepNumberIn, wizardTheme } from '../../main/onboarding-wizard/step-plan';
import { parseThemeSetting } from '@agent-harbor/webui-shared/lib/themes';
import {
  AdvancedSettingsButton,
  AdvancedSettingsDialog,
} from '../../../../webui/app/src/components/onboarding/AdvancedSettingsDialog';
import { createOnboardingAdvancedSettingsVM } from '../../../../webui/app/src/components/onboarding/session-import-settings';
import { ThemeProvider, useTheme } from '../../../../webui/app/src/contexts/ThemeContext';

import { followWebuiMotion } from '../ui-motion';

import './wizard.css';

import { WelcomeScreen } from './welcome-screen';
import { SystemSetupScreen } from './system-setup-screen';
import { FskitActivationScreen } from './fskit-activation-screen';
import { AgentSetupScreen } from './agent-setup-screen';
import { ConnectAccountScreen } from './connect-account-screen';
import { RunModesScreen } from './run-modes-screen';
import { ThemeScreen } from './theme-screen';
import { BrowserMigrationScreen } from './browser-migration-screen';
import { CompletionScreen } from './completion-screen';

const WizardApp = () => {
  const [state, setState] = createSignal<WizardState | null>(null);
  const [status, setStatus] = createSignal<OnboardingStatus | null>(null);
  const [browserProfiles, setBrowserProfiles] = createSignal<BrowserProfileBody[]>([]);
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal<string | null>(null);
  const theme = useTheme();
  const advancedSettings = createOnboardingAdvancedSettingsVM({
    onSelectionChange: selection => {
      void (window as any).electron?.wizardSetSessionImport?.(selection);
    },
  });

  onMount(async () => {
    // The WebUI's `ui.motion` / `ui.motionSpeed` (ThemeProvider marks the root).
    void followWebuiMotion((window as any).electron?.uiMotion);
    try {
      const result = await (window as any).electron.wizardGetState();
      if (result.success) {
        // Drawn in the run's theme, else the account's, else `system` (Graphite
        // on a dark OS), before any step renders (User-Onboarding.md § Step 3).
        const startTheme = parseThemeSetting(
          wizardTheme(result.state?.themeSetting, result.state?.accountTheme),
        );
        if (startTheme !== theme.setting()) theme.setSetting(startTheme);
        setState(result.state);
        setStatus(result.status);
        setBrowserProfiles(result.browserProfiles ?? []);
        const savedImport = result.state?.sessionImport ?? result.status?.session_import;
        advancedSettings.applySelection(
          savedImport || result.status?.session_import?.supported_agents
            ? {
                ...(savedImport ?? {}),
                supported_agents: result.status?.session_import?.supported_agents,
              }
            : null,
        );
      } else {
        setError(result.error || 'Failed to initialize wizard');
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Unknown error');
    } finally {
      setLoading(false);
    }
  });

  const nextStep = async () => {
    const result = await (window as any).electron.wizardNextStep();
    if (result.success) {
      const currentState = state();
      if (result.state) {
        setState(result.state);
      } else if (currentState) {
        setState({ ...currentState, currentStep: result.step });
      }
    } else {
      setError(result.error || 'Failed to navigate to next step');
    }
  };

  const previousStep = async () => {
    const result = await (window as any).electron.wizardPreviousStep();
    if (result.success) {
      const currentState = state();
      if (result.state) {
        setState(result.state);
      } else if (currentState) {
        setState({ ...currentState, currentStep: result.step });
      }
    } else {
      setError(result.error || 'Failed to navigate to previous step');
    }
  };

  const refreshStatus = async () => {
    try {
      const result = await (window as any).electron.wizardGetState();
      if (result.success) {
        setState(result.state);
        setStatus(result.status);
        setBrowserProfiles(result.browserProfiles ?? []);
      }
    } catch (err) {
      console.error('Failed to refresh status:', err);
    }
  };

  const currentStep = () => state()?.currentStep || 'welcome';
  // Both numbers come from the plan the main process navigates by, so the
  // header can never count a step the wizard skips, or skip one it shows.
  const totalSteps = () => state()?.steps?.length || state()?.totalSteps || 1;
  const stepNumber = () => stepNumberIn(state()?.steps ?? [], currentStep());

  return (
    <div class="wizard-container">
      <Show
        when={!loading() && !error()}
        fallback={
          <Show when={error()} fallback={<div class="loading">Loading...</div>}>
            <div class="error">{error()}</div>
          </Show>
        }
      >
        <div class="wizard-header">
          <div>
            <h1 class="wizard-title">Agent Harbor Setup</h1>
            <div class="wizard-progress" data-testid="wizard-progress">
              Step {stepNumber()} of {totalSteps()}
            </div>
          </div>
          <AdvancedSettingsButton vm={advancedSettings} />
        </div>

        <div class="wizard-content">
          <Show when={currentStep() === 'welcome'}>
            <WelcomeScreen onNext={nextStep} />
          </Show>

          <Show when={currentStep() === 'system-setup'}>
            <SystemSetupScreen
              state={state()!}
              status={status()!}
              onNext={nextStep}
              onBack={previousStep}
              onRefresh={refreshStatus}
            />
          </Show>

          <Show when={currentStep() === 'fskit-activation'}>
            <FskitActivationScreen
              state={state()!}
              status={status()!}
              onNext={nextStep}
              onBack={previousStep}
              onRefresh={refreshStatus}
            />
          </Show>

          <Show when={currentStep() === 'agent-setup'}>
            <AgentSetupScreen
              state={state()!}
              status={status()!}
              onNext={nextStep}
              onBack={previousStep}
              onRefresh={refreshStatus}
            />
          </Show>

          <Show when={currentStep() === 'connect-account'}>
            <ConnectAccountScreen
              state={state()!}
              status={status()!}
              onNext={nextStep}
              onBack={previousStep}
              onRefresh={refreshStatus}
            />
          </Show>

          <Show when={currentStep() === 'theme'}>
            <ThemeScreen
              state={state()!}
              status={status()!}
              onNext={nextStep}
              onBack={previousStep}
            />
          </Show>

          <Show when={currentStep() === 'run-modes'}>
            <RunModesScreen
              state={state()!}
              status={status()!}
              onNext={nextStep}
              onBack={previousStep}
            />
          </Show>

          <Show when={currentStep() === 'browser-migration'}>
            <BrowserMigrationScreen
              profiles={browserProfiles()}
              onNext={nextStep}
              onBack={previousStep}
              onRefresh={refreshStatus}
            />
          </Show>

          <Show when={currentStep() === 'completion'}>
            <CompletionScreen state={state()!} status={status()!} />
          </Show>
        </div>
        <AdvancedSettingsDialog vm={advancedSettings} />
      </Show>
    </div>
  );
};

render(
  () => (
    <ThemeProvider>
      <WizardApp />
    </ThemeProvider>
  ),
  document.getElementById('root')!,
);
