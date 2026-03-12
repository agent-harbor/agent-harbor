/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal, For } from 'solid-js';
import type { WizardState, OnboardingStatus } from '../../main/onboarding-wizard/wizard-state';

interface CompletionScreenProps {
  state: WizardState;
  status: OnboardingStatus;
}

export const CompletionScreen = (props: CompletionScreenProps) => {
  const [closing, setClosing] = createSignal(false);

  const handleLaunch = async () => {
    setClosing(true);
    // Mark wizard as complete
    await (window as any).electron.wizardComplete();
    // Close wizard window (main app window will be shown)
    await (window as any).electron.wizardClose();
  };

  const handleClose = async () => {
    setClosing(true);
    // Mark wizard as complete
    await (window as any).electron.wizardComplete();
    // Close wizard window
    await (window as any).electron.wizardClose();
  };

  return (
    <div class="completion-content">
      <div class="success-icon">✅</div>

      <h2>You are all set!</h2>

      <p style="margin-bottom: 24px;">Agent Harbor has been configured successfully.</p>

      <div style="background: #f7fafc; padding: 20px; border-radius: 6px; margin-bottom: 24px; text-align: left;">
        <p style="font-weight: 600; margin-bottom: 12px; color: #2d3748;">Selected agents:</p>
        <ul style="margin-left: 20px; color: #4a5568; line-height: 1.8;">
          <For each={props.state.selectedAgents}>{agent => <li>{agent} (authenticated)</li>}</For>
        </ul>
      </div>

      <div style="background: #e6fffa; padding: 16px; border-radius: 6px; margin-bottom: 24px; text-align: left;">
        <p style="font-weight: 600; margin-bottom: 12px; color: #234e52;">Next steps:</p>
        <ul style="margin-left: 20px; color: #234e52; line-height: 1.8;">
          <li>Create a new workspace</li>
          <li>Launch an agent session</li>
          <li>Explore the documentation</li>
        </ul>
      </div>

      <div class="wizard-footer">
        <button type="button" class="btn-secondary" onClick={handleClose} disabled={closing()}>
          Close
        </button>
        <button type="button" class="btn-primary" onClick={handleLaunch} disabled={closing()}>
          Launch Agent Harbor
        </button>
      </div>
    </div>
  );
};
