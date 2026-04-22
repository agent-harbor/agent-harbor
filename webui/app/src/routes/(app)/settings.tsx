/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal, For, Show, type JSX } from 'solid-js';
import { Title, Meta } from '@solidjs/meta';

const TABS = [
  { id: 'general', label: 'General' },
  { id: 'keyboard', label: 'Keyboard Shortcuts' },
  { id: 'agents', label: 'Agent Settings' },
  { id: 'active', label: 'Active Agents' },
] as const;

type TabId = (typeof TABS)[number]['id'];

export default function Settings(props: { initialTab?: TabId }) {
  const [activeTab, setActiveTab] = createSignal<TabId>(props.initialTab ?? 'general');

  return (
    <>
      <Title>Agent Harbor — Settings</Title>
      <Meta
        name="description"
        content="Configure Agent Harbor settings including theme, keyboard shortcuts, agents, and IDE integration"
      />
      <div class="flex h-full flex-col">
        <div class="border-b border-default px-6">
          <nav class="flex gap-0" aria-label="Settings tabs">
            <For each={TABS}>
              {tab => (
                <button
                  onClick={() => setActiveTab(tab.id)}
                  class={`px-4 py-3 text-sm font-medium border-b-2 transition-colors ${
                    activeTab() === tab.id
                      ? 'border-brand text-brand'
                      : 'border-transparent text-secondary hover:text-primary hover:border-muted'
                  }`}
                  aria-selected={activeTab() === tab.id}
                  role="tab"
                >
                  {tab.label}
                </button>
              )}
            </For>
          </nav>
        </div>

        <div class="flex-1 overflow-y-auto p-6">
          <Show when={activeTab() === 'general'}>
            <GeneralSettings />
          </Show>
          <Show when={activeTab() === 'keyboard'}>
            <KeyboardSettings />
          </Show>
          <Show when={activeTab() === 'agents'}>
            <AgentSettings />
          </Show>
          <Show when={activeTab() === 'active'}>
            <ActiveAgentsSettings />
          </Show>
        </div>
      </div>
    </>
  );
}

function SettingRow(props: { label: string; description: string; children: JSX.Element }) {
  return (
    <div class="flex items-center justify-between rounded-xl border border-default bg-surface-overlay p-4">
      <div>
        <p class="text-sm font-medium text-heading">{props.label}</p>
        <p class="text-xs text-secondary">{props.description}</p>
      </div>
      <div>{props.children}</div>
    </div>
  );
}

function GeneralSettings() {
  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-lg font-bold text-heading">General Settings</h2>
        <p class="mt-1 text-sm text-secondary">Configure your Agent Harbor preferences.</p>
      </div>
      <div class="space-y-4">
        <SettingRow label="Theme" description="Choose your preferred color theme">
          <div class="relative">
            <select class="appearance-none rounded-lg border border-default bg-surface-hover px-3 py-2 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer">
              <option>Dark (Default)</option>
              <option>Light</option>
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
        </SettingRow>
        <SettingRow label="Default IDE" description="IDE to open when launching workspaces">
          <div class="relative">
            <select class="appearance-none rounded-lg border border-default bg-surface-hover px-3 py-2 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer">
              <option>VS Code</option>
              <option>Cursor</option>
              <option>Windsurf</option>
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
        </SettingRow>
        <SettingRow
          label="Activity Lines"
          description="Number of activity lines shown on task cards"
        >
          <input
            type="number"
            value="3"
            min="1"
            max="10"
            class="w-20 rounded-lg border border-default bg-surface-hover px-3 py-2 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
          />
        </SettingRow>
      </div>
    </div>
  );
}

function KeyboardSettings() {
  const shortcuts = [
    { action: 'New Draft Task', keys: 'Ctrl+N' },
    { action: 'Navigate Up', keys: '↑' },
    { action: 'Navigate Down', keys: '↓' },
    { action: 'Launch Task', keys: 'Enter' },
    { action: 'New Line', keys: 'Shift+Enter' },
    { action: 'Next Field', keys: 'Tab' },
    { action: 'Previous Field', keys: 'Shift+Tab' },
    { action: 'Open Settings', keys: '⌘+,' },
    { action: 'Search', keys: 'Ctrl+F' },
    { action: 'Close/Cancel', keys: 'Esc' },
  ];

  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-lg font-bold text-heading">Keyboard Shortcuts</h2>
        <p class="mt-1 text-sm text-secondary">View and customize keyboard shortcuts.</p>
      </div>
      <div class="overflow-hidden rounded-xl border border-default bg-surface-overlay">
        <table class="w-full text-sm">
          <thead>
            <tr class="border-b border-default">
              <th class="px-4 py-3 text-left text-xs font-medium uppercase text-secondary">
                Action
              </th>
              <th class="px-4 py-3 text-right text-xs font-medium uppercase text-secondary">
                Shortcut
              </th>
            </tr>
          </thead>
          <tbody class="divide-y divide-default/60">
            <For each={shortcuts}>
              {s => (
                <tr class="transition-colors hover:bg-surface-hover/50">
                  <td class="px-4 py-3 text-primary">{s.action}</td>
                  <td class="px-4 py-3 text-right">
                    <kbd class="rounded border border-default bg-surface-hover px-2 py-1 font-mono text-xs text-primary">
                      {s.keys}
                    </kbd>
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </div>
    </div>
  );
}

function AgentSettings() {
  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-lg font-bold text-heading">Agent Settings</h2>
        <p class="mt-1 text-sm text-secondary">Configure default agent behavior and preferences.</p>
      </div>
      <div class="space-y-4">
        <SettingRow label="Default Agent" description="Agent used for new tasks when none selected">
          <div class="relative">
            <select class="appearance-none rounded-lg border border-default bg-surface-hover px-3 py-2 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer">
              <option>Claude Code</option>
              <option>Codex</option>
              <option>Copilot</option>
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
        </SettingRow>
        <SettingRow label="Sandbox Mode" description="Default sandbox configuration for new tasks">
          <div class="relative">
            <select class="appearance-none rounded-lg border border-default bg-surface-hover px-3 py-2 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer">
              <option>Docker (Recommended)</option>
              <option>Copy-on-Write</option>
              <option>None</option>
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
        </SettingRow>
        <SettingRow label="Working Copy Mode" description="How agent workspaces are managed">
          <div class="relative">
            <select class="appearance-none rounded-lg border border-default bg-surface-hover px-3 py-2 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer">
              <option>Isolated Copy</option>
              <option>In-Place</option>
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
        </SettingRow>
      </div>
    </div>
  );
}

function ActiveAgentsSettings() {
  const agents = [
    { name: 'Claude Code', model: 'Claude Opus 4.6', active: true },
    { name: 'Codex', model: 'GPT-5.2', active: true },
    { name: 'Copilot', model: 'GPT-4 Turbo', active: false },
    { name: 'Gemini', model: 'Gemini 3', active: false },
  ];

  return (
    <div class="max-w-2xl space-y-6">
      <div>
        <h2 class="text-lg font-bold text-heading">Active Agents</h2>
        <p class="mt-1 text-sm text-secondary">
          Manage which agents are available for task creation.
        </p>
      </div>
      <div class="space-y-3">
        <For each={agents}>
          {agent => (
            <div class="flex items-center justify-between rounded-xl border border-default bg-surface-overlay p-4 transition-all duration-200 hover:shadow-[0_0_15px_var(--brand-glow)]">
              <div>
                <p class="text-sm font-medium text-heading">{agent.name}</p>
                <p class="text-xs text-secondary">{agent.model}</p>
              </div>
              <div
                class={`flex h-5 w-9 cursor-pointer items-center rounded-full px-0.5 transition-colors ${agent.active ? 'bg-brand/60' : 'bg-surface-hover'}`}
              >
                <div
                  class={`h-4 w-4 rounded-full transition-transform ${agent.active ? 'translate-x-4 bg-brand' : 'translate-x-0 bg-secondary'}`}
                />
              </div>
            </div>
          )}
        </For>
      </div>
    </div>
  );
}
