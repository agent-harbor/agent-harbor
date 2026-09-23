/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { render } from 'solid-js/web';
import { createSignal, Show, onMount } from 'solid-js';
import type { WizardState, OnboardingStatus } from '../../main/onboarding-wizard/wizard-state';

import { WelcomeScreen } from './welcome-screen';
import { SystemSetupScreen } from './system-setup-screen';
import { FskitActivationScreen } from './fskit-activation-screen';
import { AgentSetupScreen } from './agent-setup-screen';
import { ConnectAccountScreen } from './connect-account-screen';
import { RunModesScreen } from './run-modes-screen';
import { CompletionScreen } from './completion-screen';

const WizardApp = () => {
  const [state, setState] = createSignal<WizardState | null>(null);
  const [status, setStatus] = createSignal<OnboardingStatus | null>(null);
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal<string | null>(null);

  onMount(async () => {
    try {
      const result = await (window as any).electron.wizardGetState();
      if (result.success) {
        setState(result.state);
        setStatus(result.status);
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
      if (currentState) {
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
      if (currentState) {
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
      }
    } catch (err) {
      console.error('Failed to refresh status:', err);
    }
  };

  const currentStep = () => state()?.currentStep || 'welcome';
  const totalSteps = () => state()?.totalSteps || 3;
  const stepNumber = () => {
    const s = state();
    if (!s) return 1;

    let num = 1;
    if (currentStep() === 'welcome') return num;
    num++;

    const needsSystemSetup =
      s.platform === 'darwin' && (!s.daemonInstallSucceeded || !s.cliSymlinkSucceeded);
    if (needsSystemSetup) {
      if (currentStep() === 'system-setup') return num;
      num++;
    }

    const needsFskit = s.platform === 'darwin' && !s.fskitActivated;
    if (needsFskit) {
      if (currentStep() === 'fskit-activation') return num;
      num++;
    }

    if (currentStep() === 'agent-setup') return num;
    num++;

    if (currentStep() === 'completion') return num;

    return num;
  };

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
          <h1 class="wizard-title">Agent Harbor Setup</h1>
          <div class="wizard-progress">
            Step {stepNumber()} of {totalSteps()}
          </div>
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

          <Show when={currentStep() === 'run-modes'}>
            <RunModesScreen
              state={state()!}
              status={status()!}
              onNext={nextStep}
              onBack={previousStep}
            />
          </Show>

          <Show when={currentStep() === 'completion'}>
            <CompletionScreen state={state()!} status={status()!} />
          </Show>
        </div>
      </Show>
    </div>
  );
};

render(() => <WizardApp />, document.getElementById('root')!);
