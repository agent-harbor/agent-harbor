/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CredentialsManager component.
 *
 * Table-based view for managing agent credentials. Supports adding,
 * rotating, and deleting credentials with status indicators.
 */

import { createSignal, For, Show } from 'solid-js';
import type { Credential } from '@agent-harbor/rest-client';

import {
  getCredentialStatusColor,
  getCredentialStatusLabel,
  getAgentTypeIcon,
  formatCredentialAge,
} from '../../viewmodel/credentials-vm';

// =============================================================================
// Props
// =============================================================================

export interface CredentialsManagerProps {
  /** Stored credentials */
  credentials: Credential[];
  /** Called when "Rotate" is clicked on a credential */
  onRotateCredential?: (credential: Credential) => void;
  /** Called when "Delete" is clicked on a credential */
  onDeleteCredential?: (credential: Credential) => void;
  /** Called when "Add Credential" form is submitted */
  onAddCredential?: (agentType: string, accountLabel: string, credentialData: string) => void;
}

// =============================================================================
// Constants
// =============================================================================

const STATUS_COLOR_CLASSES: Record<string, { dot: string; badge: string }> = {
  green: { dot: 'bg-green-400', badge: 'bg-green-500/10 text-green-400 border-green-500/20' },
  amber: { dot: 'bg-amber-400', badge: 'bg-amber-500/10 text-amber-400 border-amber-500/20' },
  red: { dot: 'bg-red-400', badge: 'bg-red-500/10 text-red-400 border-red-500/20' },
};

const ICON_PATHS: Record<string, string> = {
  bot: 'M12 8V4H8m8 4V4h4M5 12H2m20 0h-3M7 20v-2a2 2 0 0 1 2-2h6a2 2 0 0 1 2 2v2M12 12a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z',
  github:
    'M15 22v-4a4.8 4.8 0 0 0-1-3.5c3 0 6-2 6-5.5.08-1.25-.27-2.48-1-3.5.28-1.15.28-2.35 0-3.5 0 0-1 0-3 1.5-2.64-.5-5.36-.5-8 0C6 2 5 2 5 2c-.3 1.15-.3 2.35 0 3.5A5.4 5.4 0 0 0 4 9c0 3.5 3 5.5 6 5.5-.39.49-.68 1.05-.85 1.65S8.93 17.38 9 18v4',
  cpu: 'M18 12h2m-2 4h2M2 12h2m-2-4h2M7 2v2m4-2v2m4-2v2m4 14v2m-4 0v2m-4 0v2m-4 0v2M6 6h12v12H6z',
  sparkles:
    'M12 3l1.5 4.5L18 9l-4.5 1.5L12 15l-1.5-4.5L6 9l4.5-1.5L12 3Zm6 8l1 3 3 1-3 1-1 3-1-3-3-1 3-1 1-3Z',
  key: 'M21 2l-2 2m-7.61 7.61a5.5 5.5 0 1 1-7.778 7.778 5.5 5.5 0 0 1 7.777-7.777Zm0 0L15.5 7.5m0 0 3 3L22 7l-3-3m-3.5 3.5L19 4',
};

const AGENT_TYPES = ['Claude Code', 'GitHub Copilot', 'Codex', 'Gemini'];

// =============================================================================
// Component
// =============================================================================

export const CredentialsManager = (props: CredentialsManagerProps) => {
  const [showAddForm, setShowAddForm] = createSignal(false);
  const [newAgentType, setNewAgentType] = createSignal(AGENT_TYPES[0]!);
  const [newAccountLabel, setNewAccountLabel] = createSignal('');
  const [newCredentialData, setNewCredentialData] = createSignal('');

  const handleAdd = (e: Event) => {
    e.preventDefault();
    if (newAccountLabel().trim() && newCredentialData().trim()) {
      props.onAddCredential?.(newAgentType(), newAccountLabel(), newCredentialData());
      setShowAddForm(false);
      setNewAccountLabel('');
      setNewCredentialData('');
    }
  };

  return (
    <div class="space-y-4">
      {/* Header */}
      <div class="flex items-center justify-between">
        <div>
          <h3 class="font-mono text-sm font-semibold text-heading">Credentials</h3>
          <p class="mt-0.5 text-xs text-muted">
            Manage API keys and tokens for agent authentication.
          </p>
        </div>
        <button
          type="button"
          class="inline-flex items-center gap-1.5 rounded-lg bg-brand-primary px-3 py-1.5 text-xs font-medium text-black transition-colors hover:bg-brand-primary/90"
          onClick={() => setShowAddForm(!showAddForm())}
        >
          <svg
            class="h-3.5 w-3.5"
            fill="none"
            viewBox="0 0 24 24"
            stroke="currentColor"
            stroke-width="2.5"
          >
            <path stroke-linecap="round" stroke-linejoin="round" d="M12 4.5v15m7.5-7.5h-15" />
          </svg>
          Add Credential
        </button>
      </div>

      {/* Add credential form */}
      <Show when={showAddForm()}>
        <form
          class="rounded-lg border border-bdr-subtle bg-surface-card p-4 space-y-3"
          onSubmit={handleAdd}
        >
          <div class="grid grid-cols-2 gap-3">
            <div>
              <label class="mb-1 block text-xs font-medium text-muted">Agent Type</label>
              <div class="relative">
                <select
                  class="appearance-none cursor-pointer w-full rounded-lg border border-bdr-subtle bg-surface-page px-3 py-1.5 pr-8 text-sm text-heading focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                  value={newAgentType()}
                  onChange={e => setNewAgentType(e.currentTarget.value)}
                >
                  <For each={AGENT_TYPES}>{type => <option value={type}>{type}</option>}</For>
                </select>
                <svg
                  class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                  aria-hidden="true"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M19 9l-7 7-7-7"
                  />
                </svg>
              </div>
            </div>
            <div>
              <label class="mb-1 block text-xs font-medium text-muted">Account Label</label>
              <input
                type="text"
                class="w-full rounded-lg border border-bdr-subtle bg-surface-page px-3 py-1.5 text-sm text-heading placeholder:text-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                placeholder="e.g., work@company.com"
                value={newAccountLabel()}
                onInput={e => setNewAccountLabel(e.currentTarget.value)}
              />
            </div>
          </div>
          <div>
            <label class="mb-1 block text-xs font-medium text-muted">
              Credential (API Key / Token)
            </label>
            <input
              type="password"
              class="w-full rounded-lg border border-bdr-subtle bg-surface-page px-3 py-1.5 text-sm text-heading placeholder:text-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
              placeholder="sk-..."
              value={newCredentialData()}
              onInput={e => setNewCredentialData(e.currentTarget.value)}
            />
          </div>
          <div class="flex justify-end gap-2">
            <button
              type="button"
              class="rounded-lg px-3 py-1.5 text-xs text-secondary hover:text-heading transition-colors"
              onClick={() => setShowAddForm(false)}
            >
              Cancel
            </button>
            <button
              type="submit"
              class="rounded-lg bg-brand-primary px-3 py-1.5 text-xs font-medium text-black transition-colors hover:bg-brand-primary/90"
            >
              Save Credential
            </button>
          </div>
        </form>
      </Show>

      {/* Credentials table */}
      <Show
        when={props.credentials.length > 0}
        fallback={
          <div class="rounded-lg border border-bdr-subtle bg-surface-card px-4 py-12 text-center">
            <svg
              class="mx-auto mb-3 h-10 w-10 text-muted opacity-30"
              fill="none"
              viewBox="0 0 24 24"
              stroke="currentColor"
              stroke-width="1.5"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                d="M15.75 5.25a3 3 0 0 1 3 3m3 0a6 6 0 0 1-7.029 5.912c-.563-.097-1.159.026-1.563.43L10.5 17.25H8.25v2.25H6v2.25H2.25v-2.818c0-.597.237-1.17.659-1.591l6.499-6.499c.404-.404.527-1 .43-1.563A6 6 0 1 1 21.75 8.25Z"
              />
            </svg>
            <p class="text-sm text-muted">No credentials stored</p>
            <p class="mt-1 text-xs text-muted opacity-60">
              Add credentials to authenticate agents with external services
            </p>
          </div>
        }
      >
        <div class="overflow-hidden rounded-lg border border-bdr-subtle">
          <table class="w-full text-sm">
            <thead>
              <tr class="border-b border-bdr-subtle bg-surface-card/50">
                <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Agent
                </th>
                <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Account
                </th>
                <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Status
                </th>
                <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Age
                </th>
                <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Last Used
                </th>
                <th class="px-4 py-2.5 text-right text-xs font-medium uppercase tracking-wider text-muted">
                  Actions
                </th>
              </tr>
            </thead>
            <tbody>
              <For each={props.credentials}>
                {credential => {
                  const statusColor = getCredentialStatusColor(credential.status);
                  const statusClasses =
                    STATUS_COLOR_CLASSES[statusColor] ?? STATUS_COLOR_CLASSES['green'];
                  const iconName = getAgentTypeIcon(credential.agentType);
                  const iconPath = ICON_PATHS[iconName] ?? ICON_PATHS['key'];

                  return (
                    <tr class="border-b border-bdr-subtle last:border-b-0 bg-surface-card hover:bg-surface-hover/30 transition-colors">
                      {/* Agent type */}
                      <td class="px-4 py-3">
                        <div class="flex items-center gap-2.5">
                          <svg
                            class="h-4 w-4 text-muted shrink-0"
                            fill="none"
                            viewBox="0 0 24 24"
                            stroke="currentColor"
                            stroke-width="2"
                          >
                            <path stroke-linecap="round" stroke-linejoin="round" d={iconPath} />
                          </svg>
                          <span class="font-medium text-heading">{credential.agentType}</span>
                        </div>
                      </td>

                      {/* Account label */}
                      <td class="px-4 py-3 text-secondary">{credential.accountLabel}</td>

                      {/* Status */}
                      <td class="px-4 py-3">
                        <span
                          class={`inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-medium ${statusClasses?.badge}`}
                        >
                          <span class={`mr-1.5 h-1.5 w-1.5 rounded-full ${statusClasses?.dot}`} />
                          {getCredentialStatusLabel(credential.status)}
                        </span>
                      </td>

                      {/* Age */}
                      <td class="px-4 py-3 text-xs text-muted">
                        {formatCredentialAge(credential.createdAt)}
                      </td>

                      {/* Last used */}
                      <td class="px-4 py-3 text-xs text-muted">
                        {credential.lastUsed
                          ? new Date(credential.lastUsed).toLocaleDateString('en-US', {
                              month: 'short',
                              day: 'numeric',
                            })
                          : 'Never'}
                      </td>

                      {/* Actions */}
                      <td class="px-4 py-3 text-right">
                        <div class="flex items-center justify-end gap-1">
                          <button
                            type="button"
                            class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading"
                            onClick={() => props.onRotateCredential?.(credential)}
                          >
                            Rotate
                          </button>
                          <button
                            type="button"
                            class="rounded px-2 py-1 text-xs text-red-400 transition-colors hover:bg-red-500/10"
                            onClick={() => props.onDeleteCredential?.(credential)}
                          >
                            Delete
                          </button>
                        </div>
                      </td>
                    </tr>
                  );
                }}
              </For>
            </tbody>
          </table>
        </div>
      </Show>
    </div>
  );
};
