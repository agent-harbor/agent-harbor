/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal, onMount } from 'solid-js';
import type { WizardState, OnboardingStatus } from '../../main/onboarding-wizard/wizard-state';

interface FskitActivationScreenProps {
  state: WizardState;
  status: OnboardingStatus;
  onNext: () => void;
  onBack: () => void;
  onRefresh: () => Promise<void>;
}

export const FskitActivationScreen = (props: FskitActivationScreenProps) => {
  const [enabling, setEnabling] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [activated, setActivated] = createSignal(props.status.fskit_extension?.activated || false);

  const enableFskit = async () => {
    setEnabling(true);
    setError(null);

    try {
      const result = await (window as any).electron.wizardEnableFskit();

      if (result.success) {
        setActivated(true);

        // Mark as activated in wizard state
        await (window as any).electron.wizardFskitActivated(true);

        // Auto-advance after brief delay
        setTimeout(() => {
          props.onNext();
        }, 1500);
      } else {
        setError(result.error || 'Failed to enable extension. Please try again.');
      }
    } catch (err) {
      console.error('Failed to enable FSKit extension:', err);
      setError('Failed to enable extension. Please try again.');
    } finally {
      setEnabling(false);
    }
  };

  // Auto-enable on mount if not already activated
  onMount(() => {
    if (!activated()) {
      enableFskit();
    }
  });

  const handleSkip = () => {
    props.onNext();
  };

  return (
    <>
      <h2 style="font-size: 20px; font-weight: 600; margin-bottom: 16px;">Filesystem Extension</h2>

      <p style="margin-bottom: 16px; color: #4a5568; line-height: 1.6;">
        Agent Harbor uses a filesystem extension to provide isolated workspaces for AI agents.
      </p>

      {error() && (
        <div class="error" style="margin-bottom: 16px;">
          {error()}
        </div>
      )}

      {activated() && (
        <div style="background: #c6f6d5; color: #22543d; padding: 12px; border-radius: 6px; margin-bottom: 16px;">
          Filesystem extension enabled successfully.
        </div>
      )}

      {enabling() && (
        <div style="background: #bee3f8; color: #2c5282; padding: 12px; border-radius: 6px; margin-bottom: 16px;">
          Enabling filesystem extension...
        </div>
      )}

      <div class="wizard-footer">
        <button type="button" class="btn-secondary" onClick={props.onBack} disabled={enabling()}>
          Back
        </button>
        <div style="display: flex; gap: 12px;">
          {!activated() && !enabling() && (
            <>
              <button type="button" class="btn-secondary" onClick={handleSkip}>
                Skip for Now
              </button>
              <button type="button" class="btn-primary" onClick={enableFskit}>
                Retry
              </button>
            </>
          )}
          {activated() && (
            <button type="button" class="btn-primary" onClick={props.onNext}>
              Continue
            </button>
          )}
        </div>
      </div>
    </>
  );
};
