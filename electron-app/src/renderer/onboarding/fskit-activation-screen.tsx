/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal } from 'solid-js';
import type { WizardState, OnboardingStatus } from '../../main/onboarding-wizard/wizard-state';

interface FskitActivationScreenProps {
  state: WizardState;
  status: OnboardingStatus;
  onNext: () => void;
  onBack: () => void;
  onRefresh: () => Promise<void>;
}

export const FskitActivationScreen = (props: FskitActivationScreenProps) => {
  const [polling, setPolling] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [activated, setActivated] = createSignal(props.status.fskit_extension?.activated || false);

  let pollInterval: number | null = null;

  const startPolling = async () => {
    setPolling(true);
    setError(null);

    // Poll every 2 seconds for up to 5 minutes
    let attempts = 0;
    const maxAttempts = 150; // 5 minutes / 2 seconds

    pollInterval = window.setInterval(async () => {
      attempts++;

      try {
        await props.onRefresh();
        if (props.status.fskit_extension?.activated) {
          setActivated(true);
          setPolling(false);
          if (pollInterval !== null) {
            clearInterval(pollInterval);
            pollInterval = null;
          }

          // Mark as activated in wizard state
          await (window as any).electron.wizardFskitActivated(true);

          // Auto-advance after brief delay
          setTimeout(() => {
            props.onNext();
          }, 1500);
        }
      } catch (err) {
        console.error('Failed to check FSKit status:', err);
      }

      if (attempts >= maxAttempts) {
        setPolling(false);
        setError('Activation timeout. Please try again or skip for now.');
        if (pollInterval !== null) {
          clearInterval(pollInterval);
          pollInterval = null;
        }
      }
    }, 2000);
  };

  const handleActivate = () => {
    // In a real implementation, this would spawn the activation utility
    // For now, just start polling
    startPolling();
  };

  const handleCheckManually = async () => {
    await props.onRefresh();
    if (props.status.fskit_extension?.activated) {
      setActivated(true);
      await (window as any).electron.wizardFskitActivated(true);
      setTimeout(() => {
        props.onNext();
      }, 500);
    } else {
      setError('Extension not yet activated. Please check System Settings.');
    }
  };

  const handleSkip = () => {
    if (pollInterval !== null) {
      clearInterval(pollInterval);
      pollInterval = null;
    }
    props.onNext();
  };

  return (
    <>
      <h2 style="font-size: 20px; font-weight: 600; margin-bottom: 16px;">
        Filesystem Extension Required
      </h2>

      <p style="margin-bottom: 16px; color: #4a5568; line-height: 1.6;">
        Agent Harbor uses a filesystem extension to provide isolated workspaces.
      </p>

      <p style="margin-bottom: 16px; color: #4a5568; line-height: 1.6;">
        macOS requires manual approval for system extensions. We'll guide you through the activation
        process.
      </p>

      <div style="background: #f7fafc; padding: 16px; border-radius: 6px; margin-bottom: 24px;">
        <p style="font-weight: 600; margin-bottom: 12px; color: #2d3748;">Activation Steps:</p>
        <ol style="margin-left: 20px; color: #4a5568; line-height: 1.8;">
          <li>Click "Activate Extension" below</li>
          <li>macOS will show a notification or redirect to System Settings</li>
          <li>
            In <strong>System Settings → Privacy & Security</strong>:
            <ul style="margin-left: 20px; margin-top: 8px;">
              <li>Scroll to the "Security" section</li>
              <li>Click "Allow" next to "System software from Schelling Point Labs Inc"</li>
            </ul>
          </li>
          <li>Return to this wizard once approved</li>
        </ol>
      </div>

      {error() && (
        <div class="error" style="margin-bottom: 16px;">
          {error()}
        </div>
      )}

      {activated() && (
        <div style="background: #c6f6d5; color: #22543d; padding: 12px; border-radius: 6px; margin-bottom: 16px;">
          Extension activated ✅
        </div>
      )}

      {polling() && (
        <div style="background: #bee3f8; color: #2c5282; padding: 12px; border-radius: 6px; margin-bottom: 16px;">
          Waiting for extension activation... Check System Settings → Privacy & Security
        </div>
      )}

      <div class="wizard-footer">
        <button type="button" class="btn-secondary" onClick={props.onBack} disabled={polling()}>
          Back
        </button>
        <div style="display: flex; gap: 12px;">
          {!activated() && !polling() && (
            <>
              <button type="button" class="btn-secondary" onClick={handleSkip}>
                Skip for Now
              </button>
              <button type="button" class="btn-primary" onClick={handleActivate}>
                Activate Extension
              </button>
            </>
          )}
          {polling() && (
            <button type="button" class="btn-secondary" onClick={handleCheckManually}>
              I've Already Activated
            </button>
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
