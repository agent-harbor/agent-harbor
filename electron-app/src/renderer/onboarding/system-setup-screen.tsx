/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal } from 'solid-js';
import type { WizardState, OnboardingStatus } from '../../main/onboarding-wizard/wizard-state';

interface SystemSetupScreenProps {
  state: WizardState;
  status: OnboardingStatus;
  onNext: () => void;
  onBack: () => void;
  onRefresh: () => Promise<void>;
}

export const SystemSetupScreen = (props: SystemSetupScreenProps) => {
  const [installing, setInstalling] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [success, setSuccess] = createSignal(false);

  const needsDaemon = () => !props.status.daemon?.installed;
  const needsSymlink = () => !props.status.cli_symlink?.exists;

  const handleInstall = async () => {
    setInstalling(true);
    setError(null);

    try {
      const result = await (window as any).electron.wizardSystemSetup(
        needsDaemon(),
        needsSymlink(),
      );

      if (result.success) {
        if (result.result.errors && result.result.errors.length > 0) {
          setError(result.result.errors.join(', '));
        } else {
          setSuccess(true);
          // Refresh status to reflect changes
          await props.onRefresh();
          // Auto-advance after a brief delay
          setTimeout(() => {
            props.onNext();
          }, 1500);
        }
      } else {
        setError(result.error || 'Installation failed');
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Unknown error');
    } finally {
      setInstalling(false);
    }
  };

  const handleSkip = () => {
    props.onNext();
  };

  return (
    <>
      <h2 style="font-size: 20px; font-weight: 600; margin-bottom: 16px;">System Setup Required</h2>

      <p style="margin-bottom: 16px; color: #4a5568; line-height: 1.6;">
        Agent Harbor requires system-level setup. This is a one-time configuration that requires
        your password.
      </p>

      <p style="margin-bottom: 16px; color: #4a5568; line-height: 1.6;">Setup includes:</p>

      <ul style="margin-bottom: 24px; margin-left: 20px; color: #4a5568; line-height: 1.8;">
        {needsDaemon() && (
          <li>
            Daemon for sandboxed workspaces (runs in background, started automatically by macOS)
          </li>
        )}
        {needsSymlink() && (
          <li>
            CLI symlink (<code>/usr/local/bin/ah</code> → enables running <code>ah</code> from
            terminal)
          </li>
        )}
      </ul>

      {!needsDaemon() && !needsSymlink() && (
        <p style="color: #22543d; background: #c6f6d5; padding: 12px; border-radius: 6px; margin-bottom: 16px;">
          System setup is already complete!
        </p>
      )}

      <p style="margin-bottom: 24px; color: #718096; font-size: 14px;">
        You'll be asked for your password.
      </p>

      {error() && (
        <div class="error" style="margin-bottom: 16px;">
          {error()}
        </div>
      )}

      {success() && (
        <div style="background: #c6f6d5; color: #22543d; padding: 12px; border-radius: 6px; margin-bottom: 16px;">
          {needsDaemon() && 'Daemon installed ✅'}
          {needsDaemon() && needsSymlink() && <br />}
          {needsSymlink() && 'CLI available at /usr/local/bin/ah ✅'}
        </div>
      )}

      <div class="wizard-footer">
        <button type="button" class="btn-secondary" onClick={props.onBack} disabled={installing()}>
          Back
        </button>
        <div style="display: flex; gap: 12px;">
          {!success() && (needsDaemon() || needsSymlink()) && (
            <>
              <button
                type="button"
                class="btn-secondary"
                onClick={handleSkip}
                disabled={installing()}
              >
                Not Now
              </button>
              <button
                type="button"
                class="btn-primary"
                onClick={handleInstall}
                disabled={installing()}
              >
                {installing() ? 'Installing...' : 'Install'}
              </button>
            </>
          )}
          {(success() || (!needsDaemon() && !needsSymlink())) && (
            <button type="button" class="btn-primary" onClick={props.onNext}>
              Continue
            </button>
          )}
        </div>
      </div>
    </>
  );
};
