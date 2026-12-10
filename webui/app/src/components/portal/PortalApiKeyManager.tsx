/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * PortalApiKeyManager Component
 *
 * Allows tenant users to manage their own API keys: list, create, copy, and revoke.
 * Includes secure handling of plaintext keys (shown only once after creation).
 * This is a self-service component scoped to the current tenant only.
 */

import { createSignal, For, Show, onMount } from 'solid-js';
import { Modal } from '@agent-harbor/webui-shared/components/common/Modal';
import type {
  PortalApiKey,
  PortalApiKeyListResponse,
  PortalCreateApiKeyResponse,
} from '~/services/portal/types';
import { PortalApiError, PortalNoAnswerError } from '~/services/portal/api';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { usePortalApi } from '~/services/portal/context';

/**
 * The error banner after a create whose answer was lost: the server may have
 * created the key, and its plaintext can never be shown again
 * (specs/Design-System/WebUI/portal-and-admin.md PORT-14).
 */
const KEY_MAY_HAVE_BEEN_CREATED =
  'The key may have been created. Check the list and revoke any key you did not get.';

/**
 * The warning, and why the list it asks the user to check did not reload.
 * The warning is never replaced by the list's own error (PORT-14).
 */
const keyMayHaveBeenCreated = (loadError: string | null): string =>
  loadError
    ? `${KEY_MAY_HAVE_BEEN_CREATED} The key list did not reload: ${loadError}`
    : KEY_MAY_HAVE_BEEN_CREATED;

/** A key's state in the Status column (PORT-11). */
type KeyStatus = 'active' | 'expired' | 'revoked';

/** The status chip of each {@link KeyStatus}. */
const KEY_STATUS_CHIP: Record<KeyStatus, { label: string; tone: string }> = {
  active: { label: 'Active', tone: 'chip-success' },
  expired: { label: 'Expired', tone: 'chip-warning' },
  revoked: { label: 'Revoked', tone: 'chip-error' },
};

export interface PortalApiKeyManagerProps {
  /** Initial API keys data (for SSR) */
  initialData?: PortalApiKeyListResponse;
}

export function PortalApiKeyManager(props: PortalApiKeyManagerProps) {
  const api = usePortalApi();
  const [keys, setKeys] = createSignal<PortalApiKey[]>(props.initialData?.keys ?? []);
  const [loading, setLoading] = createSignal(!props.initialData);
  const [error, setError] = createSignal<string | null>(null);
  // Why the last read of the key list failed; while set, the table shows its
  // error state, not the rows of an older read (PORT-14).
  const [listError, setListError] = createSignal<string | null>(null);

  // Create key form state
  const [showCreateForm, setShowCreateForm] = createSignal(false);
  const [description, setDescription] = createSignal('');
  const [expiresAt, setExpiresAt] = createSignal('');
  const [creating, setCreating] = createSignal(false);

  // Newly created key (shown only once)
  const [newKey, setNewKey] = createSignal<PortalCreateApiKeyResponse | null>(null);
  const [keyCopied, setKeyCopied] = createSignal(false);

  // Revoke confirmation
  const [keyToRevoke, setKeyToRevoke] = createSignal<string | null>(null);
  const [revoking, setRevoking] = createSignal(false);

  /**
   * Fetch API keys from the API. Returns why the read failed, or null. With
   * `keepBanner` the error banner is left to the caller: it is neither
   * cleared first nor set on a failure.
   */
  async function fetchKeys(options: { keepBanner?: boolean } = {}): Promise<string | null> {
    setLoading(true);
    if (!options.keepBanner) setError(null);

    try {
      const response = await api.listApiKeys();
      setKeys(response.keys);
      setListError(null);
      return null;
    } catch (err) {
      console.error('Failed to fetch API keys:', err);
      const reason = err instanceof Error ? err.message : 'Failed to load API keys';
      setListError(reason);
      if (!options.keepBanner) setError(reason);
      return reason;
    } finally {
      setLoading(false);
    }
  }

  /**
   * Read the key list again after a failed read. The banner keeps the
   * may-have-been-created warning (without the old reason once the list
   * loads); a banner that was the read's own error follows the new read.
   */
  async function retryKeys() {
    const shown = error();
    const loadError = await fetchKeys({ keepBanner: true });
    // Another action replaced the banner meanwhile: leave it.
    if (error() !== shown) return;
    if (shown?.startsWith(KEY_MAY_HAVE_BEEN_CREATED)) setError(keyMayHaveBeenCreated(loadError));
    else setError(loadError);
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
      const request: Parameters<typeof api.createApiKey>[0] = {};
      const desc = description();
      const exp = expiresAt();
      if (desc) {
        request.description = desc;
      }
      if (exp) {
        request.expires_at = exp;
      }

      let response: PortalCreateApiKeyResponse;
      try {
        response = await api.createApiKey(request);
      } catch (err) {
        if (!(err instanceof PortalNoAnswerError)) throw err;
        // No answer: the key may exist, but its plaintext is lost. Close the
        // modal, reload the table so such a key shows, and warn (PORT-14).
        console.error('Create API key got no answer:', err);
        closeCreateForm();
        // The create is over: warn at once (the reload may hang on the same
        // network), and a new create may start while the list reloads.
        setCreating(false);
        setError(KEY_MAY_HAVE_BEEN_CREATED);
        const loadError = await fetchKeys({ keepBanner: true });
        // A reload that failed is named, since the list cannot be checked;
        // unless another action has replaced the warning meanwhile.
        if (loadError && error() === KEY_MAY_HAVE_BEEN_CREATED) {
          setError(keyMayHaveBeenCreated(loadError));
        }
        return;
      }

      // Show the new key (only shown once!)
      setNewKey(response);
      setKeyCopied(false);

      // Refresh the keys list
      void fetchKeys();

      closeCreateForm();
    } catch (err) {
      console.error('Failed to create API key:', err);
      if (err instanceof PortalApiError) {
        setError(err.message);
      } else {
        setError(err instanceof Error ? err.message : 'Failed to create API key');
      }
    } finally {
      setCreating(false);
    }
  }

  /** Close the create modal and clear its fields. */
  function closeCreateForm() {
    setDescription('');
    setExpiresAt('');
    setShowCreateForm(false);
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
      await api.revokeApiKey(keyId);

      // Refresh the keys list
      void fetchKeys();

      setKeyToRevoke(null);
    } catch (err) {
      console.error('Failed to revoke API key:', err);
      if (err instanceof PortalApiError) {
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

  /**
   * The key's status. An expired key no longer authenticates, so, like a
   * revoked one, it is dimmed and offers no Revoke (PORT-11, PORT-12).
   */
  function keyStatus(key: PortalApiKey): KeyStatus {
    if (!key.is_active) return 'revoked';
    return isExpired(key.expires_at) ? 'expired' : 'active';
  }

  return (
    <div class="space-y-6">
      {/* Header */}
      <div class="flex items-center justify-between">
        <div>
          <h2 class="text-xl font-semibold text-heading">Your API keys</h2>
          <p class="mt-1 text-sm text-secondary">
            Create and manage API keys for programmatic access. Store keys securely - they are only
            shown once.
          </p>
        </div>
        <button onClick={() => setShowCreateForm(true)} class="btn btn-primary">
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
          class="rounded-lg border border-status-error/40 bg-status-error/10 p-4 text-sm text-primary"
          role="alert"
        >
          {error()}
          {/* The list did not load: read it again from here (PORT-14). */}
          <Show when={listError() && !loading()}>
            <button
              type="button"
              onClick={() => void retryKeys()}
              class="ml-2 text-status-error-text underline"
            >
              Retry
            </button>
          </Show>
          <button onClick={() => setError(null)} class="ml-2 text-status-error-text underline">
            Dismiss
          </button>
        </div>
      </Show>

      {/* Create Key Form Modal */}
      <Show when={showCreateForm()}>
        <Modal
          title="Create New API Key"
          onClose={() => setShowCreateForm(false)}
          size="sm"
          footer={
            <>
              <button
                type="button"
                onClick={() => setShowCreateForm(false)}
                class="btn btn-secondary"
              >
                Cancel
              </button>
              <button
                type="submit"
                form="create-api-key-form"
                disabled={creating()}
                class="btn btn-primary"
              >
                <Show when={creating()}>
                  <div class="h-4 w-4 animate-spin rounded-full border-2 border-current border-t-transparent" />
                </Show>
                {creating() ? 'Creating...' : 'Create Key'}
              </button>
            </>
          }
        >
          <form id="create-api-key-form" onSubmit={handleCreateKey} class="space-y-4">
            <div>
              <label class="block text-sm font-medium text-primary">Description (optional)</label>
              <input
                type="text"
                value={description()}
                onInput={e => setDescription(e.currentTarget.value)}
                placeholder="e.g., Production API"
                maxLength={255}
                class="input mt-1 block w-full px-3 text-sm"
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
                class="input mt-1 block w-full px-3 text-sm"
              />
              <p class="mt-1 text-xs text-muted">Leave empty for a non-expiring key.</p>
            </div>
          </form>
        </Modal>
      </Show>

      {/* New Key Display Modal */}
      <Show when={newKey()}>
        <Modal
          title="API Key Created"
          onClose={dismissNewKey}
          closeOnBackdrop={false}
          size="sm"
          footer={
            <button
              type="button"
              onClick={dismissNewKey}
              class={keyCopied() ? 'btn btn-primary' : 'btn btn-secondary'}
            >
              {keyCopied() ? 'Done' : 'Close Anyway'}
            </button>
          }
        >
          <p class="mb-4 text-sm text-secondary">
            Copy this key now. You won't be able to see it again!
          </p>
          <div>
            <label class="block text-sm font-medium text-primary">Your API Key</label>
            <div class="mt-1 flex">
              <input
                type="text"
                value={newKey()!.key}
                readonly
                class="input block w-full rounded-r-none px-3 font-mono text-sm"
              />
              <button
                onClick={() => void copyKeyToClipboard()}
                class={`inline-flex items-center rounded-r-md border border-l-0 px-4 py-2 text-sm font-medium ${
                  keyCopied()
                    ? 'border-status-success/40 bg-status-success/10 text-primary'
                    : 'border-bdr bg-surface-hover text-primary hover:bg-surface-hover'
                }`}
              >
                {keyCopied() ? (
                  <>
                    <svg class="mr-1 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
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
                    <svg class="mr-1 h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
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

          <div class="mt-4 rounded-md bg-status-warning/10 p-3">
            <div class="flex">
              <svg
                class="h-5 w-5 text-status-warning"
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
              <p class="ml-2 text-sm text-primary">
                Store this key securely. It provides access to your resources.
              </p>
            </div>
          </div>
        </Modal>
      </Show>

      {/* Revoke Confirmation Modal */}
      <Show when={keyToRevoke()}>
        <Modal
          title="Revoke API Key"
          onClose={() => setKeyToRevoke(null)}
          dismissible={!revoking()}
          closeOnBackdrop={false}
          size="sm"
          footer={
            <>
              <button type="button" onClick={() => setKeyToRevoke(null)} class="btn btn-secondary">
                Cancel
              </button>
              <button
                type="button"
                onClick={() => void handleRevokeKey()}
                disabled={revoking()}
                class="btn btn-danger"
              >
                <Show when={revoking()}>
                  <div class="mr-2 h-4 w-4 animate-spin rounded-full border-2 border-current border-t-transparent" />
                </Show>
                {revoking() ? 'Revoking...' : 'Revoke Key'}
              </button>
            </>
          }
        >
          <p class="text-sm text-secondary">
            Are you sure you want to revoke this API key? Any applications using this key will
            immediately lose access.
          </p>
        </Modal>
      </Show>

      {/* Loading State */}
      <Show when={loading()}>
        <div class="flex items-center justify-center py-8">
          <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
          <span class="ml-2 text-secondary">Loading API keys...</span>
        </div>
      </Show>

      {/* Keys List */}
      {/* The list did not load: no rows of an older read, and no empty state.
          Retry is the banner's; dismissed, the banner leaves it here. */}
      <Show when={!loading() && listError()}>
        <div
          class={`rounded-lg border p-6 text-center text-sm text-secondary ${SESSION_CARD_SURFACE}`}
          data-testid="api-keys-list-error"
        >
          The key list is not loaded.
          <Show when={!error()}>
            <button
              type="button"
              onClick={() => void retryKeys()}
              class="ml-2 text-status-error-text underline"
            >
              Retry
            </button>
          </Show>
        </div>
      </Show>

      <Show when={!loading() && !listError() && keys().length > 0}>
        <div class={`overflow-hidden rounded-lg border ${SESSION_CARD_SURFACE}`}>
          <table class="min-w-full divide-y divide-bdr-subtle">
            <thead class="bg-surface-hover">
              <tr>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-muted"
                >
                  Key
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-muted"
                >
                  Description
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-muted"
                >
                  Status
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-muted"
                >
                  Created
                </th>
                <th
                  scope="col"
                  class="px-6 py-3 text-left text-xs font-medium uppercase tracking-wider text-muted"
                >
                  Last Used
                </th>
                <th scope="col" class="relative px-6 py-3">
                  <span class="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody class="divide-y divide-bdr-subtle bg-surface-overlay">
              <For each={keys()}>
                {key => (
                  <tr
                    data-key-status={keyStatus(key)}
                    class={keyStatus(key) === 'active' ? '' : 'bg-surface-hover/50'}
                  >
                    <td class="whitespace-nowrap px-6 py-4">
                      <code class="rounded bg-surface-hover px-2 py-1 font-mono text-sm">
                        {key.key_prefix}
                      </code>
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-sm text-muted">
                      {key.description || '-'}
                    </td>
                    <td class="whitespace-nowrap px-6 py-4">
                      <span class={`chip ${KEY_STATUS_CHIP[keyStatus(key)].tone}`}>
                        {KEY_STATUS_CHIP[keyStatus(key)].label}
                      </span>
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-sm text-muted">
                      {formatDate(key.created_at)}
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-sm text-muted">
                      {key.last_used_at ? formatDate(key.last_used_at) : 'Never'}
                    </td>
                    <td class="whitespace-nowrap px-6 py-4 text-right text-sm font-medium">
                      <Show when={keyStatus(key) === 'active'}>
                        <button
                          onClick={() => setKeyToRevoke(key.id)}
                          type="button"
                          class="btn btn-danger btn-sm"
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
      <Show when={!loading() && !listError() && keys().length === 0}>
        <div class="rounded-xl border-2 border-dashed border-bdr/60 p-12 text-center">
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
            <button onClick={() => setShowCreateForm(true)} class="btn btn-primary">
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
