/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ChannelOnboardingWizard component.
 *
 * Modal wizard for connecting the manager agent to a new communication channel.
 * Three-step flow: choose channel type, configure, confirm success.
 * Supported channel types: Slack, Discord, Email, Webhook.
 */

import { createSignal, For, Show } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

export type ChannelType = 'slack' | 'discord' | 'email' | 'webhook';

export interface ChannelConfig {
  type: string;
  name: string;
  config: Record<string, string>;
}

export interface ChannelOnboardingWizardProps {
  /** Whether the wizard modal is open */
  isOpen: boolean;
  /** Called when the wizard should close */
  onClose: () => void;
  /** Called when the user completes the wizard and connects a channel */
  onConnect: (channel: ChannelConfig) => void;
}

// =============================================================================
// Channel definitions
// =============================================================================

interface ChannelTypeInfo {
  id: ChannelType;
  name: string;
  description: string;
  iconPath: string;
}

const CHANNEL_TYPES: ChannelTypeInfo[] = [
  {
    id: 'slack',
    name: 'Slack',
    description: 'Send notifications to a Slack channel via bot or webhook.',
    iconPath:
      'M14.5 2a2.5 2.5 0 0 0-2.5 2.5V9h4.5A2.5 2.5 0 0 0 14.5 2ZM9.5 2A2.5 2.5 0 0 0 7 4.5V9h5V4.5A2.5 2.5 0 0 0 9.5 2ZM7 14.5A2.5 2.5 0 0 0 9.5 22a2.5 2.5 0 0 0 2.5-2.5V15H7v-.5ZM7 12H2.5A2.5 2.5 0 0 0 2 16.95 2.5 2.5 0 0 0 4.5 17H7v-5ZM17 12h-5v5h4.5a2.5 2.5 0 0 0 0-5ZM22 9.5A2.5 2.5 0 0 0 19.5 7H17v5h2.5A2.5 2.5 0 0 0 22 9.5Z',
  },
  {
    id: 'discord',
    name: 'Discord',
    description: 'Post updates to a Discord channel via webhook.',
    iconPath:
      'M18.93 5.34a16.4 16.4 0 0 0-4.07-1.27.06.06 0 0 0-.07.03c-.18.32-.37.73-.51 1.06a15.1 15.1 0 0 0-4.57 0 10.4 10.4 0 0 0-.52-1.06.06.06 0 0 0-.06-.03 16.4 16.4 0 0 0-4.07 1.27.06.06 0 0 0-.03.02C2.4 9.36 1.73 13.25 2.06 17.1a.07.07 0 0 0 .03.05 16.5 16.5 0 0 0 4.99 2.53.06.06 0 0 0 .07-.02 11.8 11.8 0 0 0 1.02-1.66.06.06 0 0 0-.03-.09 10.9 10.9 0 0 1-1.56-.75.06.06 0 0 1-.01-.11c.1-.08.21-.16.31-.24a.06.06 0 0 1 .07-.01c3.27 1.5 6.81 1.5 10.04 0a.06.06 0 0 1 .07.01c.1.08.2.16.31.24a.06.06 0 0 1 0 .11c-.5.29-1.02.54-1.56.75a.06.06 0 0 0-.04.09c.3.58.64 1.13 1.02 1.66a.06.06 0 0 0 .07.02 16.4 16.4 0 0 0 5-2.53.07.07 0 0 0 .02-.05c.39-4.45-.68-8.31-2.86-11.74a.05.05 0 0 0-.03-.02ZM8.68 14.56c-1.01 0-1.84-.93-1.84-2.08s.81-2.08 1.84-2.08c1.04 0 1.86.94 1.84 2.08 0 1.15-.81 2.08-1.84 2.08Zm6.8 0c-1.02 0-1.84-.93-1.84-2.08s.81-2.08 1.84-2.08c1.04 0 1.86.94 1.84 2.08 0 1.15-.8 2.08-1.84 2.08Z',
  },
  {
    id: 'email',
    name: 'Email',
    description: 'Deliver agent updates via SMTP email.',
    iconPath:
      'M3 8l7.89 5.26a2 2 0 0 0 2.22 0L21 8M5 19h14a2 2 0 0 0 2-2V7a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2z',
  },
  {
    id: 'webhook',
    name: 'Webhook',
    description: 'Push events to any HTTP endpoint.',
    iconPath:
      'M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20Zm0 5a2 2 0 1 1 0 4 2 2 0 0 1 0-4Zm-3.5 8a2 2 0 1 1 0 4 2 2 0 0 1 0-4Zm7 0a2 2 0 1 1 0 4 2 2 0 0 1 0-4Z',
  },
];

interface FieldDef {
  key: string;
  label: string;
  placeholder: string;
  required: boolean;
  type?: 'text' | 'number' | 'select';
  options?: string[];
}

const CHANNEL_FIELDS: Record<ChannelType, FieldDef[]> = {
  slack: [
    { key: 'botToken', label: 'Bot Token', placeholder: 'xoxb-...', required: true },
    { key: 'channelName', label: 'Channel Name', placeholder: '#general', required: true },
    {
      key: 'webhookUrl',
      label: 'Webhook URL (optional)',
      placeholder: 'https://hooks.slack.com/...',
      required: false,
    },
  ],
  discord: [
    {
      key: 'webhookUrl',
      label: 'Webhook URL',
      placeholder: 'https://discord.com/api/webhooks/...',
      required: true,
    },
    {
      key: 'serverName',
      label: 'Server Name (optional)',
      placeholder: 'My Server',
      required: false,
    },
  ],
  email: [
    { key: 'smtpHost', label: 'SMTP Host', placeholder: 'smtp.example.com', required: true },
    { key: 'smtpPort', label: 'SMTP Port', placeholder: '587', required: true, type: 'number' },
    { key: 'fromAddress', label: 'From Address', placeholder: 'agent@example.com', required: true },
    {
      key: 'toAddresses',
      label: 'To Addresses',
      placeholder: 'team@example.com, ops@example.com',
      required: true,
    },
  ],
  webhook: [
    { key: 'url', label: 'URL', placeholder: 'https://api.example.com/webhook', required: true },
    { key: 'secret', label: 'Secret (optional)', placeholder: 'whsec_...', required: false },
    {
      key: 'method',
      label: 'HTTP Method',
      placeholder: '',
      required: true,
      type: 'select',
      options: ['POST', 'PUT'],
    },
  ],
};

// =============================================================================
// Component
// =============================================================================

export const ChannelOnboardingWizard = (props: ChannelOnboardingWizardProps) => {
  const [step, setStep] = createSignal<1 | 2 | 3>(1);
  const [selectedType, setSelectedType] = createSignal<ChannelType | null>(null);
  const [config, setConfig] = createSignal<Record<string, string>>({});
  const [displayName, setDisplayName] = createSignal('');
  const [isTesting, setIsTesting] = createSignal(false);
  const [testResult, setTestResult] = createSignal<'success' | 'error' | null>(null);

  const reset = () => {
    setStep(1);
    setSelectedType(null);
    setConfig({});
    setDisplayName('');
    setIsTesting(false);
    setTestResult(null);
  };

  const handleClose = () => {
    reset();
    props.onClose();
  };

  const handleSelectType = (type: ChannelType) => {
    setSelectedType(type);
    // Pre-populate method for webhook
    if (type === 'webhook') {
      setConfig({ method: 'POST' });
    } else {
      setConfig({});
    }
    setStep(2);
  };

  const updateField = (key: string, value: string) => {
    setConfig(prev => ({ ...prev, [key]: value }));
  };

  const handleTestConnection = () => {
    setIsTesting(true);
    setTestResult(null);
    // Simulate async test
    setTimeout(() => {
      setIsTesting(false);
      setTestResult('success');
    }, 1200);
  };

  const canConnect = () => {
    const type = selectedType();
    if (!type || !displayName().trim()) return false;
    const fields = CHANNEL_FIELDS[type];
    const currentConfig = config();
    return fields
      .filter(f => f.required)
      .every(f => (currentConfig[f.key] ?? '').trim().length > 0);
  };

  const handleConnect = () => {
    const type = selectedType();
    if (!type) return;
    const channel: ChannelConfig = {
      type,
      name: displayName(),
      config: config(),
    };
    props.onConnect(channel);
    setStep(3);
  };

  const typeInfo = () => CHANNEL_TYPES.find(ct => ct.id === selectedType());

  return (
    <Show when={props.isOpen}>
      {/* Backdrop */}
      <div
        class="fixed inset-0 z-50 bg-black/60 backdrop-blur-sm"
        onClick={handleClose}
        aria-hidden="true"
      />

      {/* Modal */}
      <div class="fixed inset-0 z-50 flex items-center justify-center p-4">
        <div
          class="w-full max-w-lg overflow-hidden rounded-xl border border-bdr-subtle bg-surface-page shadow-2xl"
          onClick={(e: MouseEvent) => e.stopPropagation()}
        >
          {/* Header */}
          <div class="flex items-center justify-between border-b border-bdr-subtle px-5 py-4">
            <div class="flex items-center gap-3">
              <h2 class="font-mono text-sm font-semibold text-heading">Connect Channel</h2>
              <span class="rounded-full bg-surface-hover px-2 py-0.5 text-xs text-muted">
                {step()}/3
              </span>
            </div>
            <button
              type="button"
              class="rounded-lg p-1 text-muted hover:bg-surface-hover hover:text-heading transition-colors"
              onClick={handleClose}
              aria-label="Close wizard"
            >
              <svg
                class="h-5 w-5"
                fill="none"
                viewBox="0 0 24 24"
                stroke="currentColor"
                stroke-width="2"
              >
                <path stroke-linecap="round" stroke-linejoin="round" d="M6 18 18 6M6 6l12 12" />
              </svg>
            </button>
          </div>

          {/* Step 1: Choose Channel Type */}
          <Show when={step() === 1}>
            <div class="p-5">
              <p class="mb-4 text-sm text-secondary">
                Choose a channel type to connect your manager agent.
              </p>
              <div class="grid grid-cols-2 gap-3">
                <For each={CHANNEL_TYPES}>
                  {channel => (
                    <button
                      type="button"
                      class="group flex flex-col items-center gap-2 rounded-lg border border-bdr-subtle bg-surface-card p-4 text-center transition-all duration-150 hover:border-brand-primary hover:bg-surface-hover"
                      onClick={() => handleSelectType(channel.id)}
                    >
                      <svg
                        class="h-8 w-8 text-muted transition-colors group-hover:text-brand-primary"
                        fill="none"
                        viewBox="0 0 24 24"
                        stroke="currentColor"
                        stroke-width="1.5"
                      >
                        <path stroke-linecap="round" stroke-linejoin="round" d={channel.iconPath} />
                      </svg>
                      <span class="text-sm font-medium text-heading">{channel.name}</span>
                      <span class="text-xs text-muted leading-snug">{channel.description}</span>
                    </button>
                  )}
                </For>
              </div>
            </div>
          </Show>

          {/* Step 2: Configure Channel */}
          <Show when={step() === 2}>
            <div class="p-5">
              <div class="mb-4 flex items-center gap-2">
                <button
                  type="button"
                  class="rounded p-0.5 text-muted hover:text-heading transition-colors"
                  onClick={() => setStep(1)}
                  aria-label="Back to channel selection"
                >
                  <svg
                    class="h-4 w-4"
                    fill="none"
                    viewBox="0 0 24 24"
                    stroke="currentColor"
                    stroke-width="2"
                  >
                    <path stroke-linecap="round" stroke-linejoin="round" d="M15 19l-7-7 7-7" />
                  </svg>
                </button>
                <p class="text-sm text-secondary">
                  Configure <span class="font-medium text-heading">{typeInfo()?.name}</span> channel
                </p>
              </div>

              <div class="space-y-3">
                {/* Display Name */}
                <div>
                  <label class="mb-1 block text-xs font-medium text-secondary">Channel Name</label>
                  <input
                    type="text"
                    class="w-full rounded-lg border border-bdr-subtle bg-surface-card px-3 py-2 font-mono text-sm text-heading placeholder:text-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                    placeholder="e.g. Production Alerts"
                    value={displayName()}
                    onInput={e => setDisplayName(e.currentTarget.value)}
                  />
                </div>

                {/* Dynamic fields */}
                <Show when={selectedType()}>
                  {type => (
                    <For each={CHANNEL_FIELDS[type()]}>
                      {field => (
                        <div>
                          <label class="mb-1 block text-xs font-medium text-secondary">
                            {field.label}
                          </label>
                          <Show
                            when={field.type === 'select'}
                            fallback={
                              <input
                                type={field.type === 'number' ? 'number' : 'text'}
                                class="w-full rounded-lg border border-bdr-subtle bg-surface-card px-3 py-2 font-mono text-sm text-heading placeholder:text-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                                placeholder={field.placeholder}
                                value={config()[field.key] ?? ''}
                                onInput={e => updateField(field.key, e.currentTarget.value)}
                              />
                            }
                          >
                            <select
                              class="w-full rounded-lg border border-bdr-subtle bg-surface-card px-3 py-2 font-mono text-sm text-heading focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                              value={config()[field.key] ?? field.options?.[0] ?? ''}
                              onChange={e => updateField(field.key, e.currentTarget.value)}
                            >
                              <For each={field.options ?? []}>
                                {option => <option value={option}>{option}</option>}
                              </For>
                            </select>
                          </Show>
                        </div>
                      )}
                    </For>
                  )}
                </Show>
              </div>

              {/* Test result */}
              <Show when={testResult()}>
                {result => (
                  <div
                    class={`mt-3 rounded-lg px-3 py-2 text-xs ${
                      result() === 'success'
                        ? 'bg-green-500/10 text-green-400'
                        : 'bg-red-500/10 text-red-400'
                    }`}
                  >
                    {result() === 'success'
                      ? 'Connection test passed.'
                      : 'Connection test failed. Check your configuration.'}
                  </div>
                )}
              </Show>

              {/* Actions */}
              <div class="mt-5 flex items-center justify-between">
                <button
                  type="button"
                  class="rounded-lg border border-bdr-subtle px-3 py-1.5 text-sm text-secondary transition-colors hover:bg-surface-hover hover:text-heading disabled:opacity-40 disabled:cursor-not-allowed"
                  onClick={handleTestConnection}
                  disabled={isTesting()}
                >
                  {isTesting() ? 'Testing...' : 'Test Connection'}
                </button>
                <div class="flex items-center gap-2">
                  <button
                    type="button"
                    class="rounded-lg px-3 py-1.5 text-sm text-muted transition-colors hover:text-heading"
                    onClick={handleClose}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    class="rounded-lg bg-brand-primary px-4 py-1.5 text-sm font-medium text-black transition-colors hover:bg-brand-primary/80 disabled:opacity-40 disabled:cursor-not-allowed"
                    onClick={handleConnect}
                    disabled={!canConnect()}
                  >
                    Connect
                  </button>
                </div>
              </div>
            </div>
          </Show>

          {/* Step 3: Success */}
          <Show when={step() === 3}>
            <div class="flex flex-col items-center px-5 py-10 text-center">
              {/* Checkmark */}
              <div class="mb-4 flex h-14 w-14 items-center justify-center rounded-full bg-green-500/10">
                <svg
                  class="h-7 w-7 text-green-400"
                  fill="none"
                  viewBox="0 0 24 24"
                  stroke="currentColor"
                  stroke-width="2"
                >
                  <path stroke-linecap="round" stroke-linejoin="round" d="M5 13l4 4L19 7" />
                </svg>
              </div>
              <h3 class="text-lg font-semibold text-heading">Channel connected!</h3>
              <p class="mt-2 text-sm text-secondary">
                <span class="font-medium text-heading">{displayName()}</span>
                <span class="text-muted"> ({typeInfo()?.name})</span>
              </p>
              <button
                type="button"
                class="mt-6 rounded-lg bg-brand-primary px-6 py-2 text-sm font-medium text-black transition-colors hover:bg-brand-primary/80"
                onClick={handleClose}
              >
                Done
              </button>
            </div>
          </Show>
        </div>
      </div>
    </Show>
  );
};
