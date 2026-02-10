/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Admin Settings Page
 *
 * Configure admin-specific preferences and settings.
 * Includes:
 * - Default quota settings for new tenants
 * - Notification preferences
 * - Security settings
 */

import { Title } from '@solidjs/meta';
import { createSignal, Show } from 'solid-js';

export default function AdminSettingsPage() {
  const [saving, setSaving] = createSignal(false);
  const [success, setSuccess] = createSignal(false);

  // Placeholder settings state
  const [defaultMaxRequests, setDefaultMaxRequests] = createSignal('');
  const [defaultMaxStorage, setDefaultMaxStorage] = createSignal('');
  const [enableNotifications, setEnableNotifications] = createSignal(true);
  const [emailOnNewTenant, setEmailOnNewTenant] = createSignal(true);
  const [emailOnQuotaWarning, setEmailOnQuotaWarning] = createSignal(true);

  /**
   * Handle save settings.
   */
  async function handleSave(e: Event) {
    e.preventDefault();
    setSaving(true);
    setSuccess(false);

    // Simulate API call
    await new Promise(resolve => setTimeout(resolve, 1000));

    setSaving(false);
    setSuccess(true);

    // Clear success message after 3 seconds
    setTimeout(() => setSuccess(false), 3000);
  }

  return (
    <>
      <Title>Settings - Agent Harbor Admin</Title>

      <div class="space-y-6">
        {/* Page Header */}
        <div>
          <h1 class="text-2xl font-bold text-gray-900">Admin Settings</h1>
          <p class="mt-1 text-sm text-gray-500">
            Configure global admin preferences and default settings.
          </p>
        </div>

        {/* Success Message */}
        <Show when={success()}>
          <div
            class="rounded-lg border border-green-200 bg-green-50 p-4 text-sm text-green-700"
            role="status"
          >
            Settings saved successfully!
          </div>
        </Show>

        <form onSubmit={handleSave} class="space-y-6">
          {/* Default Quotas Section */}
          <div class="rounded-lg border border-gray-200 bg-white p-6 shadow-sm">
            <h2 class="text-lg font-medium text-gray-900">Default Quotas for New Tenants</h2>
            <p class="mt-1 text-sm text-gray-500">
              These settings will be applied as defaults when creating new tenants.
            </p>

            <div class="mt-6 grid grid-cols-1 gap-6 sm:grid-cols-2">
              <div>
                <label class="block text-sm font-medium text-gray-700">
                  Default Max Requests/Day
                </label>
                <input
                  type="number"
                  value={defaultMaxRequests()}
                  onInput={e => setDefaultMaxRequests(e.currentTarget.value)}
                  placeholder="Leave empty for unlimited"
                  min="0"
                  class="mt-1 block w-full rounded-md border border-gray-300 px-3 py-2 shadow-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
                />
              </div>

              <div>
                <label class="block text-sm font-medium text-gray-700">Default Max Storage</label>
                <input
                  type="text"
                  value={defaultMaxStorage()}
                  onInput={e => setDefaultMaxStorage(e.currentTarget.value)}
                  placeholder="e.g., 10GB or leave empty"
                  class="mt-1 block w-full rounded-md border border-gray-300 px-3 py-2 shadow-sm focus:border-blue-500 focus:outline-none focus:ring-1 focus:ring-blue-500"
                />
              </div>
            </div>
          </div>

          {/* Notification Preferences */}
          <div class="rounded-lg border border-gray-200 bg-white p-6 shadow-sm">
            <h2 class="text-lg font-medium text-gray-900">Notification Preferences</h2>
            <p class="mt-1 text-sm text-gray-500">Configure how you receive admin notifications.</p>

            <div class="mt-6 space-y-4">
              <div class="flex items-center">
                <input
                  type="checkbox"
                  id="enable-notifications"
                  checked={enableNotifications()}
                  onChange={e => setEnableNotifications(e.currentTarget.checked)}
                  class="h-4 w-4 rounded border-gray-300 text-blue-600 focus:ring-blue-500"
                />
                <label for="enable-notifications" class="ml-3 text-sm text-gray-700">
                  Enable email notifications
                </label>
              </div>

              <Show when={enableNotifications()}>
                <div class="ml-6 space-y-4 border-l-2 border-gray-200 pl-4">
                  <div class="flex items-center">
                    <input
                      type="checkbox"
                      id="email-new-tenant"
                      checked={emailOnNewTenant()}
                      onChange={e => setEmailOnNewTenant(e.currentTarget.checked)}
                      class="h-4 w-4 rounded border-gray-300 text-blue-600 focus:ring-blue-500"
                    />
                    <label for="email-new-tenant" class="ml-3 text-sm text-gray-700">
                      Notify when a new tenant is created
                    </label>
                  </div>

                  <div class="flex items-center">
                    <input
                      type="checkbox"
                      id="email-quota-warning"
                      checked={emailOnQuotaWarning()}
                      onChange={e => setEmailOnQuotaWarning(e.currentTarget.checked)}
                      class="h-4 w-4 rounded border-gray-300 text-blue-600 focus:ring-blue-500"
                    />
                    <label for="email-quota-warning" class="ml-3 text-sm text-gray-700">
                      Notify when a tenant approaches quota limits (90%)
                    </label>
                  </div>
                </div>
              </Show>
            </div>
          </div>

          {/* Security Settings */}
          <div class="rounded-lg border border-gray-200 bg-white p-6 shadow-sm">
            <h2 class="text-lg font-medium text-gray-900">Security Settings</h2>
            <p class="mt-1 text-sm text-gray-500">Configure security-related preferences.</p>

            <div class="mt-6 space-y-4">
              <div class="rounded-lg bg-gray-50 p-4">
                <h3 class="text-sm font-medium text-gray-900">API Key Settings</h3>
                <p class="mt-1 text-sm text-gray-500">
                  API keys are generated with 256-bit entropy and stored using Argon2id hashing.
                  This cannot be configured and ensures maximum security.
                </p>
              </div>

              <div class="rounded-lg bg-gray-50 p-4">
                <h3 class="text-sm font-medium text-gray-900">Audit Logging</h3>
                <p class="mt-1 text-sm text-gray-500">
                  All administrative actions and security events are logged to the audit trail.
                  Audit logs are retained indefinitely for compliance purposes.
                </p>
              </div>

              <div class="rounded-lg bg-gray-50 p-4">
                <h3 class="text-sm font-medium text-gray-900">Session Security</h3>
                <p class="mt-1 text-sm text-gray-500">
                  Admin sessions automatically expire after 30 minutes of inactivity. All sessions
                  are encrypted using TLS 1.3.
                </p>
              </div>
            </div>
          </div>

          {/* Danger Zone */}
          <div class="rounded-lg border border-red-200 bg-red-50 p-6">
            <h2 class="text-lg font-medium text-red-900">Danger Zone</h2>
            <p class="mt-1 text-sm text-red-700">
              These actions are destructive and cannot be undone.
            </p>

            <div class="mt-6 space-y-4">
              <div class="flex items-center justify-between rounded-lg border border-red-200 bg-white p-4">
                <div>
                  <h3 class="text-sm font-medium text-gray-900">Purge Deleted Tenants</h3>
                  <p class="text-sm text-gray-500">
                    Permanently remove all soft-deleted tenant data from the database.
                  </p>
                </div>
                <button
                  type="button"
                  class="rounded-md border border-red-300 bg-white px-4 py-2 text-sm font-medium text-red-700 hover:bg-red-50"
                  onClick={() =>
                    window.alert('This feature would permanently delete soft-deleted tenant data.')
                  }
                >
                  Purge Data
                </button>
              </div>

              <div class="flex items-center justify-between rounded-lg border border-red-200 bg-white p-4">
                <div>
                  <h3 class="text-sm font-medium text-gray-900">Reset All API Keys</h3>
                  <p class="text-sm text-gray-500">
                    Revoke all active API keys across all tenants. This will disrupt all API access.
                  </p>
                </div>
                <button
                  type="button"
                  class="rounded-md border border-red-300 bg-white px-4 py-2 text-sm font-medium text-red-700 hover:bg-red-50"
                  onClick={() =>
                    window.alert('This feature would revoke all API keys across all tenants.')
                  }
                >
                  Revoke All Keys
                </button>
              </div>
            </div>
          </div>

          {/* Save Button */}
          <div class="flex justify-end">
            <button
              type="submit"
              disabled={saving()}
              class="inline-flex items-center rounded-md bg-blue-600 px-4 py-2 text-sm font-medium text-white hover:bg-blue-700 focus:outline-none focus:ring-2 focus:ring-blue-500 focus:ring-offset-2 disabled:opacity-50"
            >
              <Show when={saving()}>
                <div class="mr-2 h-4 w-4 animate-spin rounded-full border-2 border-white border-t-transparent" />
              </Show>
              {saving() ? 'Saving...' : 'Save Settings'}
            </button>
          </div>
        </form>
      </div>
    </>
  );
}
