/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Step 9, "Completion Screen" (User-Onboarding.md § GUI Step 9): the account
 * and what the vault pull brought, the selected agents (marked when the vault
 * provided them), and the next steps. Either button records completion
 * through `POST /api/onboard/complete`.
 */

import { createSignal, For, Show } from 'solid-js';
import type { WizardState, OnboardingStatus } from '../../main/onboarding-wizard/wizard-state';
import {
  agentDisplayName,
  completionAccountLines,
  completionAgentSuffix,
} from '../../main/onboarding-wizard/vault-sync-steps';

interface CompletionScreenProps {
  state: WizardState;
  status: OnboardingStatus;
}

export const CompletionScreen = (props: CompletionScreenProps) => {
  const [closing, setClosing] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  const accountLines = () => completionAccountLines(props.status.platformConnection);
  const agentStatus = (name: string) => props.status.agents.find(a => a.name === name);

  /**
   * Record completion, then close the wizard. A completion the server did not
   * record keeps the wizard open with the reason, because closing it anyway
   * would bring the wizard back on the next launch with no explanation.
   */
  const finish = async () => {
    setClosing(true);
    setError(null);
    const result = await (window as any).electron.wizardComplete();
    if (result && result.success === false) {
      setError(result.error || 'Failed to record that setup is complete');
      setClosing(false);
      return;
    }
    // Closing the wizard window leaves the main app window in front.
    await (window as any).electron.wizardClose();
  };

  return (
    <div class="completion-content" data-testid="completion-screen">
      <div class="success-icon">✅</div>

      <h2>You are all set!</h2>

      <p style="margin-bottom: 24px;">Agent Harbor has been configured successfully.</p>

      <Show when={accountLines().length > 0}>
        <div
          style="background: #f7fafc; padding: 20px; border-radius: 6px; margin-bottom: 16px; text-align: left;"
          data-testid="completion-account"
        >
          <p style="font-weight: 600; margin-bottom: 12px; color: #2d3748;">Account &amp; Vault:</p>
          <ul style="margin-left: 20px; color: #4a5568; line-height: 1.8;">
            <For each={accountLines()}>{line => <li>{line}</li>}</For>
          </ul>
        </div>
      </Show>

      <div
        style="background: #f7fafc; padding: 20px; border-radius: 6px; margin-bottom: 24px; text-align: left;"
        data-testid="completion-agents"
      >
        <p style="font-weight: 600; margin-bottom: 12px; color: #2d3748;">Selected agents:</p>
        <ul style="margin-left: 20px; color: #4a5568; line-height: 1.8;">
          <For each={props.state.selectedAgents}>
            {agent => (
              <li>
                {agentDisplayName(agent)} {completionAgentSuffix(agentStatus(agent))}
              </li>
            )}
          </For>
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

      <Show when={error()}>
        <p class="screen-error" data-testid="completion-error">
          {error()}
        </p>
      </Show>

      <div class="wizard-footer">
        <button
          type="button"
          class="btn-secondary"
          onClick={finish}
          disabled={closing()}
          data-testid="completion-close"
        >
          Close
        </button>
        <button
          type="button"
          class="btn-primary"
          onClick={finish}
          disabled={closing()}
          data-testid="completion-launch"
        >
          Launch Agent Harbor
        </button>
      </div>
    </div>
  );
};
