/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * ApiKeyManager Component
 *
 * Manages API keys for a tenant: list, create, copy, and revoke keys.
 * Includes secure handling of plaintext keys (shown only once after creation).
 */

import { createSignal, For, Show, onMount } from 'solid-js';
import type { ApiKey, ApiKeyListResponse, CreateApiKeyResponse } from '~/services/admin/types';
import { adminApiClient, AdminApiError } from '~/services/admin/api';

export interface ApiKeyManagerProps {
  /** Tenant ID */
  tenantId: string;
  /** Initial API keys data (for SSR) */
  initialData?: ApiKeyListResponse;
}

export function ApiKeyManager(props: ApiKeyManagerProps) {
  const [keys, setKeys] = createSignal<ApiKey[]>(props.initialData?.keys ?? []);
  const [loading, setLoading] = createSignal(!props.initialData);
  const [error, setError] = createSignal<string | null>(null);

  // Create key form state
  const [showCreateForm, setShowCreateForm] = createSignal(false);
  const [description, setDescription] = createSignal('');
  const [expiresAt, setExpiresAt] = createSignal('');
  const [creating, setCreating] = createSignal(false);

  // Newly created key (shown only once)
  const [newKey, setNewKey] = createSignal<CreateApiKeyResponse | null>(null);
  const [keyCopied, setKeyCopied] = createSignal(false);

  // Revoke confirmation
  const [keyToRevoke, setKeyToRevoke] = createSignal<string | null>(null);
  const [revoking, setRevoking] = createSignal(false);

  /**
   * Fetch API keys from the API.
   */
  async function fetchKeys() {
    setLoading(true);
    setError(null);

    try {
      const response = await adminApiClient.listApiKeys(props.tenantId);
      setKeys(response.keys);
    } catch (err) {
      console.error('Failed to fetch API keys:', err);
      setError(err instanceof Error ? err.message : 'Failed to load API keys');
    } finally {
      setLoading(false);
    }
  }

  // Load keys on mount
  onMount(() => {
    if (!props.initialData) {
      void fetchKeys();
    }
  });

  /**
   * Create a new API key.
   */
  async function handleCreateKey(e: Event) {
    e.preventDefault();

    setCreating(true);
    setError(null);

    try {
      // Build request object, only including defined values to satisfy exactOptionalPropertyTypes
      const request: Parameters<typeof adminApiClient.createApiKey>[1] = {};
      const desc = description();
      const exp = expiresAt();
      if (desc) {
        request.description = desc;
      }
      if (exp) {
        request.expires_at = exp;
      }

      const response = await adminApiClient.createApiKey(props.tenantId, request);

      // Show the new key (only shown once!)
      setNewKey(response);
      setKeyCopied(false);

      // Refresh the keys list
      void fetchKeys();

      // Reset form
      setDescription('');
      setExpiresAt('');
      setShowCreateForm(false);
    } catch (err) {
      console.error('Failed to create API key:', err);
      if (err instanceof AdminApiError) {
        setError(err.message);
      } else {
        setError(err instanceof Error ? err.message : 'Failed to create API key');
      }
    } finally {
      setCreating(false);
    }
  }

  /**
   * Copy the new key to clipboard.
   */
  async function copyKeyToClipboard() {
    const key = newKey()?.key;
    if (!key) return;

    try {
      await navigator.clipboard.writeText(key);
      setKeyCopied(true);
    } catch (err) {
      console.error('Failed to copy to clipboard:', err);
      setError('Failed to copy to clipboard. Please copy manually.');
    }
  }

  /**
   * Dismiss the new key modal.
   */
  function dismissNewKey() {
    if (!keyCopied()) {
      const confirmed = window.confirm(
        'You have not copied the API key. Once you dismiss this dialog, you will not be able to see the key again. Are you sure?',
      );
      if (!confirmed) return;
    }
    setNewKey(null);
  }

  /**
   * Revoke an API key.
   */
  async function handleRevokeKey() {
    const keyId = keyToRevoke();
    if (!keyId) return;

    setRevoking(true);
    setError(null);

    try {
      await adminApiClient.revokeApiKey(props.tenantId, keyId);

      // Refresh the keys list
      void fetchKeys();

      setKeyToRevoke(null);
    } catch (err) {
      console.error('Failed to revoke API key:', err);
      if (err instanceof AdminApiError) {
        setError(err.message);
      } else {
        setError(err instanceof Error ? err.message : 'Failed to revoke API key');
      }
    } finally {
      setRevoking(false);
    }
  }

  /**
   * Format date for display.
   */
  function formatDate(isoString: string): string {
    try {
      return new Date(isoString).toLocaleDateString('en-US', {
        year: 'numeric',
        month: 'short',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
      });
    } catch {
      return isoString;
    }
  }

  /**
   * Check if a key is expired.
   */
  function isExpired(expiresAt?: string): boolean {
    if (!expiresAt) return false;
    return new Date(expiresAt) < new Date();
  }

  return (
    <div class="space-y-6">
      {/* Header */}
      <div class="flex items-center justify-between">
        <div>
          <h2 class="text-lg font-medium text-heading">API Keys</h2>
          <p class="mt-1 text-sm text-secondary">
            Manage API keys for authentication. Store keys securely - they are only shown once.
          </p>
        </div>
        <button
          onClick={() => setShowCreateForm(true)}
          class="inline-flex items-center rounded-md bg-brand px-4 py-2 text-sm font-medium text-black shadow-[0_0_15px_rgba(0,255,247,0.3)] hover:bg-brand-hover hover:shadow-[0_0_20px_rgba(0,255,247,0.4)] focus:outline-none focus:ring-2 focus:ring-brand focus:ring-offset-2"
        >
          <svg class="mr-2 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M12 4v16m8-8H4"
            />
          </svg>
          Create Key
        </button>
      </div>

      {/* Error Message */}
      <Show when={error()}>
        <div
          class="rounded-lg border border-red-500/30 bg-red-900/20 p-4 text-sm text-red-400"
          role="alert"
        >
          {error()}
          <button
            onClick={() => setError(null)}
            class="ml-2 text-red-400 underline hover:text-red-300"
          >
            Dismiss
          </button>
        </div>
      </Show>

      {/* Create Key Form Modal */}
      <Show when={showCreateForm()}>
        <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
          <div class="w-full max-w-md rounded-xl bg-surface-overlay border border-default p-6 shadow-xl">
            <h3 class="text-lg font-medium text-heading">Create New API Key</h3>

            <form onSubmit={handleCreateKey} class="mt-4 space-y-4">
              <div>
                <label class="block text-sm font-medium text-primary">Description (optional)</label>
                <input
                  type="text"
                  value={description()}
                  onInput={e => setDescription(e.currentTarget.value)}
                  placeholder="e.g., Production API"
                  maxLength={255}
                  class="mt-1 block w-full rounded-lg border border-default bg-surface-hover text-primary placeholder-muted px-3 py-2 shadow-sm focus:border-brand focus:outline-none focus:ring-1 focus:ring-brand"
                />
              </div>

              <div>
                <label class="block text-sm font-medium text-primary">
                  Expiration Date (optional)
                </label>
                <input
                  type="datetime-local"
                  value={expiresAt()}
                  onInput={e => setExpiresAt(e.currentTarget.value)}
                  min={new Date().toISOString().slice(0, 16)}
                  class="mt-1 block w-full rounded-lg border border-default bg-surface-hover text-primary px-3 py-2 shadow-sm focus:border-brand focus:outline-none focus:ring-1 focus:ring-brand"
                />
                <p class="mt-1 text-xs text-secondary">Leave empty for a non-expiring key.</p>
              </div>

              <div class="flex justify-end space-x-3 pt-4">
                <button
                  type="button"
                  onClick={() => setShowCreateForm(false)}
                  class="rounded-md border border-default bg-surface-hover px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={creating()}
                  class="inline-flex items-center rounded-md bg-brand px-4 py-2 text-sm font-medium text-black shadow-[0_0_15px_rgba(0,255,247,0.3)] hover:bg-brand-hover hover:shadow-[0_0_20px_rgba(0,255,247,0.4)] disabled:opacity-50"
                >
                  <Show when={creating()}>
                    <div class="mr-2 h-4 w-4 animate-spin rounded-full border-2 border-white border-t-transparent" />
                  </Show>
                  {creating() ? 'Creating...' : 'Create Key'}
                </button>
              </div>
            </form>
          </div>
        </div>
      </Show>

      {/* New Key Display Modal */}
      <Show when={newKey()}>
        <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
          <div class="w-full max-w-lg rounded-xl bg-surface-overlay border border-default p-6 shadow-xl">
            <div class="flex items-start">
              <div class="flex h-10 w-10 items-center justify-center rounded-full bg-green-900/30">
                <svg
                  class="h-6 w-6 text-green-400"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M9 12l2 2 4-4m6 2a9 9 0 11-18 0 9 9 0 0118 0z"
                  />
                </svg>
              </div>
              <div class="ml-4 flex-1">
                <h3 class="text-lg font-medium text-heading">API Key Created</h3>
                <p class="mt-1 text-sm text-secondary">
                  Copy this key now. You won't be able to see it again!
                </p>
              </div>
            </div>

            <div class="mt-4">
              <label class="block text-sm font-medium text-primary">Your API Key</label>
              <div class="mt-1 flex">
                <input
                  type="text"
                  value={newKey()!.key}
                  readonly
                  class="block w-full rounded-l-md border border-default bg-surface-hover text-primary px-3 py-2 font-mono text-sm"
                />
                <button
                  onClick={() => void copyKeyToClipboard()}
                  class={`inline-flex items-center rounded-r-md border border-l-0 px-4 py-2 text-sm font-medium ${
                    keyCopied()
                      ? 'border-green-500/30 bg-green-900/20 text-green-400'
                      : 'border-default bg-surface-hover text-primary hover:bg-surface-hover'
                  }`}
                >
                  {keyCopied() ? (
                    <>
                      <svg
                        class="mr-1 h-4 w-4"
                        fill="none"
                        stroke="currentColor"
                        viewBox="0 0 24 24"
                      >
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M5 13l4 4L19 7"
                        />
                      </svg>
                      Copied!
                    </>
                  ) : (
                    <>
                      <svg
                        class="mr-1 h-4 w-4"
                        fill="none"
                        stroke="currentColor"
                        viewBox="0 0 24 24"
                      >
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"
                        />
                      </svg>
                      Copy
                    </>
                  )}
                </button>
              </div>
            </div>

            <div class="mt-4 rounded-md bg-yellow-900/20 p-3">
              <div class="flex">
                <svg
                  class="h-5 w-5 text-yellow-400"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z"
                  />
                </svg>
                <p class="ml-2 text-sm text-yellow-400">
                  Store this key securely. It provides access to your tenant's resources.
                </p>
              </div>
            </div>

            <div class="mt-6 flex justify-end">
              <button
                onClick={dismissNewKey}
                class={`rounded-md px-4 py-2 text-sm font-medium ${
                  keyCopied()
                    ? 'bg-brand text-black shadow-[0_0_15px_rgba(0,255,247,0.3)] hover:bg-brand-hover hover:shadow-[0_0_20px_rgba(0,255,247,0.4)]'
                    : 'border border-default bg-surface-hover text-primary hover:bg-surface-hover'
                }`}
              >
                {keyCopied() ? 'Done' : 'Close Anyway'}
              </button>
            </div>
          </div>
        </div>
      </Show>

      {/* Revoke Confirmation Modal */}
      <Show when={keyToRevoke()}>
        <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
          <div class="w-full max-w-md rounded-xl bg-surface-overlay border border-default p-6 shadow-xl">
            <div class="flex items-start">
              <div class="flex h-10 w-10 items-center justify-center rounded-full bg-red-900/30">
                <svg
                  class="h-6 w-6 text-red-400"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z"
                  />
                </svg>
              </div>
              <div class="ml-4">
                <h3 class="text-lg font-medium text-heading">Revoke API Key</h3>
                <p class="mt-1 text-sm text-secondary">
                  Are you sure you want to revoke this API key? Any applications using this key will
                  immediately lose access.
                </p>
              </div>
            </div>

            <div class="mt-6 flex justify-end space-x-3">
              <button
                onClick={() => setKeyToRevoke(null)}
                class="rounded-md border border-default bg-surface-hover px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover"
              >
                Cancel
              </button>
              <button
                onClick={() => void handleRevokeKey()}
                disabled={revoking()}
                class="inline-flex items-center rounded-md bg-red-600 px-4 py-2 text-sm font-medium text-heading hover:bg-red-700 disabled:opacity-50"
              >
                <Show when={revoking()}>
                  <div class="mr-2 h-4 w-4 animate-spin rounded-full border-2 border-white border-t-transparent" />
                </Show>
                {revoking() ? 'Revoking...' : 'Revoke Key'}
              </button>
            </div>
          </div>
        </div>
      </Show>

      {/* Loading State */}
      <Show when={loading()}>
        <div class="flex items-center justify-center py-8">
          <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
          <span class="ml-2 text-secondary">Loading API keys...</span>
        </div>
      </Show>

      {/* Keys List */}
      <Show when={!loading() && keys().length > 0}>
        <div class="overflow-hidden rounded-xl border border-subtle bg-surface-overlay shadow-sm">
          <table class="min-w-full divide-y divide-border-subtle">
            <thead class="bg-surface-hover">
              <tr>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  Key
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  Description
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  Status
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  Created
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-secondary"
                >
                  Last Used
                </th>
                <th scope="col" class="relative px-6 py-3">
                  <span class="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody class="divide-y divide-border-subtle bg-surface-overlay">
              <For each={keys()}>
                {key => (
                  <tr class={!key.is_active ? 'bg-surface-hover/50' : ''}>
                    <td class="whitespace-nowrap px-6 py-4">
                      <code class="rounded bg-surface-hover px-2 py-1 font-mono text-sm text-primary">
                        {key.key_prefix}
                      </code>
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-sm text-secondary">
                      {key.description || '-'}
                    </td>
                    <td class="whitespace-nowrap px-6 py-4">
                      <Show
                        when={key.is_active}
                        fallback={
                          <span class="inline-flex rounded-full bg-red-900/30 px-2 py-1 text-xs font-semibold text-red-400">
                            Revoked
                          </span>
                        }
                      >
                        <Show
                          when={!isExpired(key.expires_at)}
                          fallback={
                            <span class="inline-flex rounded-full bg-yellow-900/30 px-2 py-1 text-xs font-semibold text-yellow-400">
                              Expired
                            </span>
                          }
                        >
                          <span class="inline-flex rounded-full bg-green-900/30 px-2 py-1 text-xs font-semibold text-green-400">
                            Active
                          </span>
                        </Show>
                      </Show>
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-sm text-secondary">
                      {formatDate(key.created_at)}
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-sm text-secondary">
                      {key.last_used_at ? formatDate(key.last_used_at) : 'Never'}
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-right text-sm font-medium">
                      <Show when={key.is_active}>
                        <button
                          onClick={() => setKeyToRevoke(key.id)}
                          class="text-red-400 hover:text-red-300"
                        >
                          Revoke
                        </button>
                      </Show>
                    </td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </div>
      </Show>

      {/* Empty State */}
      <Show when={!loading() && keys().length === 0}>
        <div class="rounded-xl border-2 border-dashed border-default/60 p-12 text-center">
          <svg
            class="mx-auto h-12 w-12 text-secondary"
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M15 7a2 2 0 012 2m4 0a6 6 0 01-7.743 5.743L11 17H9v2H7v2H4a1 1 0 01-1-1v-2.586a1 1 0 01.293-.707l5.964-5.964A6 6 0 1121 9z"
            />
          </svg>
          <h3 class="mt-2 text-sm font-medium text-heading">No API keys</h3>
          <p class="mt-1 text-sm text-secondary">
            Create an API key to enable programmatic access.
          </p>
          <div class="mt-6">
            <button
              onClick={() => setShowCreateForm(true)}
              class="inline-flex items-center rounded-lg bg-brand px-4 py-2 text-sm font-medium text-black shadow-[0_0_15px_rgba(0,255,247,0.3)] hover:bg-brand-hover hover:shadow-[0_0_20px_rgba(0,255,247,0.4)]"
            >
              <svg class="mr-2 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M12 4v16m8-8H4"
                />
              </svg>
              Create API Key
            </button>
          </div>
        </div>
      </Show>
    </div>
  );
}
