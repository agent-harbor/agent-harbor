/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Step 6, "Agent Setup (Skips Already-Synced Credentials)"
 * (User-Onboarding.md § GUI Step 6).
 *
 * Agents whose credential the vault (or the local registry) already holds are
 * badged and pre-selected and are never offered an import. Import is offered
 * only for a credential found in a local system location; Authenticate for
 * every installed agent Agent Harbor holds nothing for. The row decisions live
 * in `vault-sync-steps.ts`, where the `unit` project tests them.
 */

import { createEffect, createSignal, For, on, Show } from 'solid-js';
import type {
  AgentStatusBody,
  WizardState,
  OnboardingStatus,
} from '../../main/onboarding-wizard/wizard-state';
import {
  agentDisplayName,
  agentRowView,
  initialAgentSelection,
  mergeAgentSelection,
} from '../../main/onboarding-wizard/vault-sync-steps';

interface AgentSetupScreenProps {
  state: WizardState;
  status: OnboardingStatus;
  onNext: () => void;
  onBack: () => void;
  onRefresh: () => Promise<void>;
}

/** The account name the wizard imports and authenticates into, as the TUI's `i` / `a`. */
const ACCOUNT_NAME = 'default';

export const AgentSetupScreen = (props: AgentSetupScreenProps) => {
  const [selectedAgents, setSelectedAgents] = createSignal<Set<string>>(
    initialAgentSelection(
      props.status.agents,
      props.state.selectedAgents || [],
      props.state.agentSetupComplete === true,
    ),
  );
  const [error, setError] = createSignal<string | null>(null);
  const [saving, setSaving] = createSignal(false);
  const [busyAgent, setBusyAgent] = createSignal<string | null>(null);

  // A re-read agent list (after an import or an authentication) keeps the
  // user's choices and ticks only agents that became synced in it.
  createEffect(
    on(
      () => props.status.agents,
      (next: AgentStatusBody[], previous: AgentStatusBody[] | undefined) => {
        if (!previous) return;
        setSelectedAgents(mergeAgentSelection(previous, next, selectedAgents()));
      },
    ),
  );

  const toggleAgent = (agentName: string) => {
    const current = new Set(selectedAgents());
    if (current.has(agentName)) {
      current.delete(agentName);
    } else {
      current.add(agentName);
    }
    setSelectedAgents(current);
    setError(null);
  };

  /**
   * Run an import or an authentication for `agentName`, then re-read the
   * status so its badge shows what Agent Harbor now holds.
   */
  const runCredentialAction = async (
    agentName: string,
    action: () => Promise<any>,
    verb: string,
  ) => {
    setBusyAgent(agentName);
    setError(null);
    try {
      const result = await action();
      if (result?.success && result.result?.success) {
        await props.onRefresh();
      } else {
        const reason = result?.result?.error ?? result?.error;
        setError(`Could not ${verb} ${agentDisplayName(agentName)}${reason ? `: ${reason}` : '.'}`);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Unknown error');
    } finally {
      setBusyAgent(null);
    }
  };

  const handleImportCredentials = (agentName: string) =>
    runCredentialAction(
      agentName,
      () => (window as any).electron.wizardImportCredentials(agentName, ACCOUNT_NAME),
      'import the credentials of',
    );

  const handleAuthenticate = (agentName: string) =>
    runCredentialAction(
      agentName,
      () => (window as any).electron.wizardReauthProvider(agentName, ACCOUNT_NAME),
      'authenticate',
    );

  const handleContinue = async () => {
    const selected = Array.from(selectedAgents());

    if (selected.length === 0) {
      setError('Please select at least one agent to continue.');
      return;
    }

    setSaving(true);
    setError(null);

    try {
      const result = await (window as any).electron.wizardSaveAgents(
        props.state.selectedMultiplexer,
        selected,
      );

      if (result.success) {
        props.onNext();
      } else {
        setError(result.error || 'Failed to save agent selections');
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Unknown error');
    } finally {
      setSaving(false);
    }
  };

  return (
    <>
      <h2 style="font-size: 20px; font-weight: 600; margin-bottom: 16px;">
        Set up your coding agents
      </h2>

      <p style="margin-bottom: 24px; color: #4a5568; line-height: 1.6;">
        Select one or more agents to use with Agent Harbor. Agents whose credentials were synced
        from your vault are already authenticated and selected.
      </p>

      {error() && (
        <div class="error" style="margin-bottom: 16px;" data-testid="agent-setup-error">
          {error()}
        </div>
      )}

      <ul class="checkbox-list" style="margin-bottom: 24px;">
        <For each={props.status.agents}>
          {agent => {
            const view = () => agentRowView(agent);
            const isBusy = () => busyAgent() === agent.name;

            return (
              <li class="checkbox-item" data-testid={`agent-row-${agent.name}`}>
                <input
                  type="checkbox"
                  id={`agent-${agent.name}`}
                  checked={selectedAgents().has(agent.name)}
                  disabled={!view().selectable || isBusy()}
                  onChange={() => view().selectable && toggleAgent(agent.name)}
                />
                <label for={`agent-${agent.name}`} class="agent-name">
                  {agentDisplayName(agent.name)}
                </label>
                <span
                  class={`agent-status ${view().badgeClass}`}
                  data-testid={`agent-badge-${agent.name}`}
                >
                  {view().badge}
                </span>
                <Show when={view().canImport && !isBusy()}>
                  <button
                    type="button"
                    class="btn-secondary"
                    style="padding: 6px 12px; font-size: 12px;"
                    disabled={busyAgent() !== null}
                    data-testid={`agent-import-${agent.name}`}
                    onClick={() => handleImportCredentials(agent.name)}
                  >
                    Import Credentials
                  </button>
                </Show>
                <Show when={view().canAuthenticate && !isBusy()}>
                  <button
                    type="button"
                    class="btn-secondary"
                    style="padding: 6px 12px; font-size: 12px;"
                    disabled={busyAgent() !== null}
                    data-testid={`agent-authenticate-${agent.name}`}
                    onClick={() => handleAuthenticate(agent.name)}
                  >
                    Authenticate
                  </button>
                </Show>
                <Show when={isBusy()}>
                  <span style="font-size: 12px; color: #718096;">Working…</span>
                </Show>
              </li>
            );
          }}
        </For>
      </ul>

      <div
        style="margin-bottom: 16px; color: #4a5568; font-size: 14px;"
        data-testid="agent-selected-count"
      >
        {selectedAgents().size} {selectedAgents().size === 1 ? 'agent' : 'agents'} selected
      </div>

      <div class="wizard-footer">
        <button type="button" class="btn-secondary" onClick={props.onBack} disabled={saving()}>
          Back
        </button>
        <button
          type="button"
          class="btn-primary"
          onClick={handleContinue}
          disabled={saving() || selectedAgents().size === 0}
        >
          {saving() ? 'Saving...' : 'Continue'}
        </button>
      </div>
    </>
  );
};
