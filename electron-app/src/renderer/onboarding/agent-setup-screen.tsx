/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal, For, Show } from 'solid-js';
import type { WizardState, OnboardingStatus } from '../../main/onboarding-wizard/wizard-state';

interface AgentSetupScreenProps {
  state: WizardState;
  status: OnboardingStatus;
  onNext: () => void;
  onBack: () => void;
  onRefresh: () => Promise<void>;
}

export const AgentSetupScreen = (props: AgentSetupScreenProps) => {
  const [selectedAgents, setSelectedAgents] = createSignal<Set<string>>(
    new Set(props.state.selectedAgents || []),
  );
  const [error, setError] = createSignal<string | null>(null);
  const [saving, setSaving] = createSignal(false);
  const [importingAgent, setImportingAgent] = createSignal<string | null>(null);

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

  const handleImportCredentials = async (agentName: string) => {
    setImportingAgent(agentName);
    setError(null);

    try {
      const result = await (window as any).electron.wizardImportCredentials(agentName, 'default');

      if (result.success && result.result.success) {
        // Refresh status to show updated authentication
        await props.onRefresh();
      } else {
        setError(`Failed to import credentials for ${agentName}`);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Unknown error');
    } finally {
      setImportingAgent(null);
    }
  };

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

  const isAgentSelectable = (agent: any) => {
    return agent.installed && agent.authenticated;
  };

  const getAgentStatus = (agent: any) => {
    if (!agent.installed) {
      return { text: 'Not installed', class: 'status-not-installed' };
    }
    if (!agent.authenticated) {
      return { text: 'Not authenticated', class: 'status-not-authenticated' };
    }
    return { text: 'Authenticated ✓', class: 'status-authenticated' };
  };

  return (
    <>
      <h2 style="font-size: 20px; font-weight: 600; margin-bottom: 16px;">
        Set up your coding agents
      </h2>

      <p style="margin-bottom: 24px; color: #4a5568; line-height: 1.6;">
        Select one or more agents to use with Agent Harbor.
      </p>

      {error() && (
        <div class="error" style="margin-bottom: 16px;">
          {error()}
        </div>
      )}

      <ul class="checkbox-list" style="margin-bottom: 24px;">
        <For each={props.status.agents}>
          {agent => {
            const selectable = isAgentSelectable(agent);
            const status = getAgentStatus(agent);
            const isSelected = selectedAgents().has(agent.name);
            const isImporting = importingAgent() === agent.name;

            return (
              <li class="checkbox-item">
                <input
                  type="checkbox"
                  id={`agent-${agent.name}`}
                  checked={isSelected}
                  disabled={!selectable || isImporting}
                  onChange={() => selectable && toggleAgent(agent.name)}
                />
                <label for={`agent-${agent.name}`} class="agent-name">
                  {agent.name}
                </label>
                <span class={`agent-status ${status.class}`}>{status.text}</span>
                <Show when={agent.installed && !agent.authenticated && !isImporting}>
                  <button
                    type="button"
                    class="btn-secondary"
                    style="padding: 6px 12px; font-size: 12px;"
                    onClick={() => handleImportCredentials(agent.name)}
                  >
                    Import Credentials
                  </button>
                </Show>
                <Show when={isImporting}>
                  <span style="font-size: 12px; color: #718096;">Importing...</span>
                </Show>
              </li>
            );
          }}
        </For>
      </ul>

      <div style="margin-bottom: 16px; color: #4a5568; font-size: 14px;">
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
