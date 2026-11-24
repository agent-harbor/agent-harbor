/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * BrowserProfileManager component.
 *
 * Table-based view for managing browser automation profiles. Supports adding,
 * checking status, launching login flows, and deleting profiles with
 * status badges and agent-type grouping.
 */

import { createSignal, For, Show } from 'solid-js';
import type { BrowserProfile, BrowserProfileAgent } from '@agent-harbor/rest-client';

import {
  getAgentIcon,
  getAgentLabel,
  getProfileStatusColor,
  getProfileStatusLabel,
  groupByAgent,
  sortProfiles,
} from '../../viewmodel/browser-profiles-vm';

// =============================================================================
// Props
// =============================================================================

export interface BrowserProfileManagerProps {
  /** Browser profiles to display */
  profiles: BrowserProfile[];
  /** Called when "Check Status" is clicked */
  onCheckStatus?: (profile: BrowserProfile) => void;
  /** Called when "Launch Login" is clicked */
  onLaunchLogin?: (profile: BrowserProfile) => void;
  /** Called when "Delete" is clicked (after confirmation) */
  onDeleteProfile?: (profile: BrowserProfile) => void;
  /** Called when "Add Profile" form is submitted */
  onAddProfile?: (agent: BrowserProfileAgent, name: string, loginUrl?: string) => void;
}

// =============================================================================
// Constants
// =============================================================================

const STATUS_COLOR_CLASSES: Record<string, { dot: string; badge: string }> = {
  green: {
    dot: 'bg-status-success',
    badge: 'bg-status-success/10 text-primary border-status-success/40',
  },
  amber: {
    dot: 'bg-status-warning',
    badge: 'bg-status-warning/10 text-primary border-status-warning/40',
  },
  red: { dot: 'bg-status-error', badge: 'bg-status-error/10 text-primary border-status-error/40' },
  gray: { dot: 'bg-muted', badge: 'bg-surface-hover/50 text-secondary border-bdr' },
};

const ICON_PATHS: Record<string, string> = {
  cpu: 'M18 12h2m-2 4h2M2 12h2m-2-4h2M7 2v2m4-2v2m4-2v2m4 14v2m-4 0v2m-4 0v2m-4 0v2M6 6h12v12H6z',
  bot: 'M12 8V4H8m8 4V4h4M5 12H2m20 0h-3M7 20v-2a2 2 0 0 1 2-2h6a2 2 0 0 1 2 2v2M12 12a3 3 0 1 0 0-6 3 3 0 0 0 0 6Z',
  sparkles:
    'M12 3l1.5 4.5L18 9l-4.5 1.5L12 15l-1.5-4.5L6 9l4.5-1.5L12 3Zm6 8l1 3 3 1-3 1-1 3-1-3-3-1 3-1 1-3Z',
  zap: 'M13 2 3 14h9l-1 10 10-12h-9l1-10z',
  globe:
    'M12 22c5.523 0 10-4.477 10-10S17.523 2 12 2 2 6.477 2 12s4.477 10 10 10ZM2 12h20M12 2a15.3 15.3 0 0 1 4 10 15.3 15.3 0 0 1-4 10 15.3 15.3 0 0 1-4-10 15.3 15.3 0 0 1 4-10Z',
};

const AGENT_OPTIONS: BrowserProfileAgent[] = ['chatgpt', 'claude', 'gemini', 'grok', 'custom'];

// =============================================================================
// Component
// =============================================================================

export const BrowserProfileManager = (props: BrowserProfileManagerProps) => {
  const [showAddForm, setShowAddForm] = createSignal(false);
  const [newAgent, setNewAgent] = createSignal<BrowserProfileAgent>('chatgpt');
  const [newName, setNewName] = createSignal('');
  const [newLoginUrl, setNewLoginUrl] = createSignal('');
  const [confirmDeleteId, setConfirmDeleteId] = createSignal<string | null>(null);

  const handleAdd = (e: Event) => {
    e.preventDefault();
    if (newName().trim()) {
      props.onAddProfile?.(newAgent(), newName(), newLoginUrl() || undefined);
      setShowAddForm(false);
      setNewName('');
      setNewLoginUrl('');
    }
  };

  const handleDelete = (profile: BrowserProfile) => {
    if (confirmDeleteId() === profile.id) {
      props.onDeleteProfile?.(profile);
      setConfirmDeleteId(null);
    } else {
      setConfirmDeleteId(profile.id);
    }
  };

  const sorted = () => sortProfiles(props.profiles);
  const grouped = () => groupByAgent(sorted());

  return (
    <div class="space-y-4">
      {/* Header */}
      <div class="flex items-center justify-between">
        <div>
          <h3 class="text-base font-semibold text-heading">Browser Profiles</h3>
          <p class="mt-0.5 text-xs text-muted">
            Manage browser profiles for AI agent web automation.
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
          Add Profile
        </button>
      </div>

      {/* Add profile form */}
      <Show when={showAddForm()}>
        <form
          class="rounded-lg border border-bdr-subtle bg-surface-card p-4 space-y-3"
          onSubmit={handleAdd}
        >
          <div class="grid grid-cols-2 gap-3">
            <div>
              <label class="mb-1 block text-xs font-medium text-muted">Agent</label>
              <div class="relative">
                <select
                  class="appearance-none cursor-pointer w-full rounded-lg border border-bdr-subtle bg-surface-page px-3 py-1.5 pr-8 text-sm text-heading focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                  value={newAgent()}
                  onChange={e => setNewAgent(e.currentTarget.value as BrowserProfileAgent)}
                >
                  <For each={AGENT_OPTIONS}>
                    {agent => <option value={agent}>{getAgentLabel(agent)}</option>}
                  </For>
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
              <label class="mb-1 block text-xs font-medium text-muted">Profile Name</label>
              <input
                type="text"
                class="w-full rounded-lg border border-bdr-subtle bg-surface-page px-3 py-1.5 text-sm text-heading placeholder:text-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                placeholder="e.g., Work Account"
                value={newName()}
                onInput={e => setNewName(e.currentTarget.value)}
              />
            </div>
          </div>
          <div>
            <label class="mb-1 block text-xs font-medium text-muted">
              Custom Login URL (optional)
            </label>
            <input
              type="url"
              class="w-full rounded-lg border border-bdr-subtle bg-surface-page px-3 py-1.5 text-sm text-heading placeholder:text-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
              placeholder="https://..."
              value={newLoginUrl()}
              onInput={e => setNewLoginUrl(e.currentTarget.value)}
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
              Create Profile
            </button>
          </div>
        </form>
      </Show>

      {/* Profiles table grouped by agent */}
      <Show
        when={props.profiles.length > 0}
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
                d="M12 22c5.523 0 10-4.477 10-10S17.523 2 12 2 2 6.477 2 12s4.477 10 10 10ZM2 12h20"
              />
            </svg>
            <p class="text-sm text-muted">No browser profiles configured.</p>
            <p class="mt-1 text-xs text-muted opacity-60">
              Add a profile to enable AI agent integrations.
            </p>
          </div>
        }
      >
        <For each={Object.entries(grouped())}>
          {([agent, agentProfiles]) => {
            const iconName = getAgentIcon(agent as BrowserProfileAgent);
            const iconPath = ICON_PATHS[iconName] ?? ICON_PATHS['globe'];

            return (
              <div class="space-y-1">
                {/* Agent group header */}
                <div class="flex items-center gap-2 px-1 py-1.5">
                  <svg
                    class="h-4 w-4 text-muted shrink-0"
                    fill="none"
                    viewBox="0 0 24 24"
                    stroke="currentColor"
                    stroke-width="2"
                  >
                    <path stroke-linecap="round" stroke-linejoin="round" d={iconPath} />
                  </svg>
                  <span class="text-xs font-semibold uppercase tracking-wider text-muted">
                    {getAgentLabel(agent as BrowserProfileAgent)}
                  </span>
                  <span class="text-xs text-muted opacity-50">({agentProfiles.length})</span>
                </div>

                {/* Profiles table for this agent */}
                <div class="overflow-hidden rounded-lg border border-bdr-subtle">
                  <table class="w-full text-sm">
                    <thead>
                      <tr class="border-b border-bdr-subtle bg-surface-card/50">
                        <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                          Profile
                        </th>
                        <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                          Status
                        </th>
                        <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                          Username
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
                      <For each={agentProfiles}>
                        {profile => {
                          const statusColor = getProfileStatusColor(profile.status);
                          const statusClasses =
                            STATUS_COLOR_CLASSES[statusColor] ?? STATUS_COLOR_CLASSES['gray'];

                          return (
                            <tr class="border-b border-bdr-subtle last:border-b-0 bg-surface-card hover:bg-surface-hover/30 transition-colors">
                              {/* Profile name */}
                              <td class="px-4 py-3">
                                <span class="font-medium text-heading">{profile.name}</span>
                              </td>

                              {/* Status */}
                              <td class="px-4 py-3">
                                <span
                                  class={`inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-medium ${statusClasses?.badge}`}
                                >
                                  <span
                                    class={`mr-1.5 h-1.5 w-1.5 rounded-full ${statusClasses?.dot}`}
                                  />
                                  {getProfileStatusLabel(profile.status)}
                                </span>
                              </td>

                              {/* Username */}
                              <td class="px-4 py-3 text-secondary">
                                {profile.username || '\u2014'}
                              </td>

                              {/* Last used */}
                              <td class="px-4 py-3 text-xs text-muted">
                                {profile.lastUsed
                                  ? new Date(profile.lastUsed).toLocaleDateString('en-US', {
                                      month: 'short',
                                      day: 'numeric',
                                      hour: 'numeric',
                                      minute: '2-digit',
                                    })
                                  : 'Never'}
                              </td>

                              {/* Actions */}
                              <td class="px-4 py-3 text-right">
                                <div class="flex items-center justify-end gap-1">
                                  <button
                                    type="button"
                                    class="rounded px-2 py-1 text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-heading"
                                    onClick={() => props.onCheckStatus?.(profile)}
                                  >
                                    Check Status
                                  </button>
                                  <button
                                    type="button"
                                    class="rounded px-2 py-1 text-xs text-brand-primary transition-colors hover:bg-brand-primary/10"
                                    onClick={() => props.onLaunchLogin?.(profile)}
                                  >
                                    Launch Login
                                  </button>
                                  <button
                                    type="button"
                                    class={`rounded px-2 py-1 text-xs transition-colors ${
                                      confirmDeleteId() === profile.id
                                        ? 'bg-status-error/10 text-primary font-medium'
                                        : 'text-status-error-text hover:bg-status-error/10'
                                    }`}
                                    onClick={() => handleDelete(profile)}
                                  >
                                    {confirmDeleteId() === profile.id ? 'Confirm?' : 'Delete'}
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
              </div>
            );
          }}
        </For>
      </Show>
    </div>
  );
};
