/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Organization Settings Page (M13)
 *
 * Displays org info (name, slug, plan, created date) with an editable name
 * field, and a danger zone for deleting the organization.
 */

import { createSignal, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import {
  validateOrgName,
  validateDeleteConfirmation,
  formatOrgCreatedDate,
} from '@agent-harbor/platform/src/viewmodel/org-settings-vm';
import { apiClient } from '~/lib/api';
import type { OrgSettings } from '~/lib/api';

// =============================================================================
// Mock data — will be replaced with real API calls once org context is wired
// =============================================================================

const MOCK_ORG_ID = 'org-1';

const INITIAL_SETTINGS: OrgSettings = {
  id: 'org-1',
  name: 'Acme Corp',
  slug: 'acme-corp',
  plan: 'team',
  createdAt: '2025-01-15T10:00:00Z',
};

// =============================================================================
// Helpers
// =============================================================================

function planBadgeClasses(plan: string): string {
  switch (plan) {
    case 'enterprise':
      return 'bg-purple-900/40 text-purple-400 border-purple-700';
    case 'team':
      return 'bg-cyan-900/40 text-cyan-400 border-cyan-700';
    default:
      return 'bg-surface-hover text-secondary border-default';
  }
}

// =============================================================================
// Component
// =============================================================================

export default function SettingsRoute() {
  const [orgSettings, setOrgSettings] = createSignal<OrgSettings>(INITIAL_SETTINGS);
  const [orgName, setOrgName] = createSignal(INITIAL_SETTINGS.name);
  const [nameError, setNameError] = createSignal('');
  const [saving, setSaving] = createSignal(false);
  const [saveSuccess, setSaveSuccess] = createSignal(false);

  // Delete modal state
  const [showDeleteModal, setShowDeleteModal] = createSignal(false);
  const [deleteSlugInput, setDeleteSlugInput] = createSignal('');
  const [deleting, setDeleting] = createSignal(false);
  const [deleteError, setDeleteError] = createSignal('');

  // Action feedback
  const [actionError, setActionError] = createSignal('');

  const isNameDirty = () => orgName() !== orgSettings().name;
  const isDeleteConfirmed = () => validateDeleteConfirmation(deleteSlugInput(), orgSettings().slug);

  // ---------------------------------------------------------------------------
  // Handlers
  // ---------------------------------------------------------------------------

  async function handleSaveName(e: Event) {
    e.preventDefault();
    setNameError('');
    setActionError('');
    setSaveSuccess(false);

    const err = validateOrgName(orgName());
    if (err) {
      setNameError(err);
      return;
    }

    setSaving(true);
    try {
      const updated = await apiClient.updateOrgSettings(MOCK_ORG_ID, {
        name: orgName(),
      });
      setOrgSettings(updated);
      setSaveSuccess(true);
      setTimeout(() => setSaveSuccess(false), 3000);
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to update organization name');
    } finally {
      setSaving(false);
    }
  }

  async function handleDeleteOrg() {
    setDeleteError('');
    setDeleting(true);
    try {
      await apiClient.deleteOrg(MOCK_ORG_ID, { confirmSlug: deleteSlugInput() });
      window.location.href = '/';
    } catch (err: unknown) {
      setDeleteError(err instanceof Error ? err.message : 'Failed to delete organization');
    } finally {
      setDeleting(false);
    }
  }

  // ---------------------------------------------------------------------------
  // Render
  // ---------------------------------------------------------------------------

  return (
    <>
      <Title>Organization Settings - Agent Harbor</Title>
      <PlatformOnly feature="teams" featureLabel="Organization Settings">
        <div class="mx-auto max-w-3xl px-4 py-8">
          <div class="mb-6">
            <h1 class="font-mono text-2xl font-bold text-primary">Organization Settings</h1>
            <p class="mt-1 font-mono text-sm text-secondary">
              Manage your organization's details and preferences
            </p>
          </div>

          <Show when={actionError()}>
            <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
              {actionError()}
            </div>
          </Show>

          <div class="mb-8 rounded-lg border border-default bg-surface-card p-6">
            <h2 class="mb-4 font-mono text-lg font-semibold text-primary">
              Organization Information
            </h2>

            <form onSubmit={handleSaveName} class="space-y-4">
              <div>
                <label for="org-name" class="mb-1.5 block font-mono text-sm text-primary">
                  Organization Name
                </label>
                <div class="flex items-center gap-3">
                  <input
                    id="org-name"
                    type="text"
                    value={orgName()}
                    onInput={e => {
                      setOrgName(e.currentTarget.value);
                      setNameError('');
                      setSaveSuccess(false);
                    }}
                    class="flex-1 rounded-md border border-default bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                  />
                  <button
                    type="submit"
                    disabled={saving() || !isNameDirty()}
                    class="rounded-md bg-brand-primary px-4 py-2 font-mono text-sm font-semibold text-inverse transition-colors hover:bg-brand-hover disabled:opacity-50"
                  >
                    {saving() ? 'Saving...' : 'Save'}
                  </button>
                </div>
                <Show when={nameError()}>
                  <p class="mt-1 font-mono text-xs text-status-error">{nameError()}</p>
                </Show>
                <Show when={saveSuccess()}>
                  <p class="mt-1 font-mono text-xs text-status-success">
                    Organization name updated
                  </p>
                </Show>
              </div>

              <div>
                <label class="mb-1.5 block font-mono text-sm text-primary">Slug</label>
                <div class="rounded-md border border-default bg-surface-overlay/50 px-3 py-2 font-mono text-sm text-secondary">
                  {orgSettings().slug}
                </div>
              </div>

              <div>
                <label class="mb-1.5 block font-mono text-sm text-primary">Current Plan</label>
                <span
                  class={`inline-block rounded border px-2.5 py-1 font-mono text-xs font-semibold capitalize ${planBadgeClasses(orgSettings().plan)}`}
                >
                  {orgSettings().plan}
                </span>
              </div>

              <div>
                <p class="font-mono text-sm text-secondary">
                  {formatOrgCreatedDate(orgSettings().createdAt)}
                </p>
              </div>
            </form>
          </div>

          <div class="rounded-lg border-2 border-red-800 bg-surface-card p-6">
            <h2 class="mb-2 font-mono text-lg font-semibold text-status-error">Danger Zone</h2>
            <p class="mb-4 font-mono text-sm text-secondary">
              Deleting an organization is permanent and cannot be undone. All data, members, and
              billing information will be removed.
            </p>
            <button
              type="button"
              onClick={() => {
                setShowDeleteModal(true);
                setDeleteSlugInput('');
                setDeleteError('');
              }}
              class="rounded-md border border-red-700 bg-red-900/20 px-4 py-2 font-mono text-sm font-semibold text-status-error transition-colors hover:bg-red-900/40"
            >
              Delete Organization
            </button>
          </div>

          <Show when={showDeleteModal()}>
            <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
              <div class="w-full max-w-md rounded-lg border border-default bg-surface-card p-6">
                <h2 class="mb-2 font-mono text-lg font-bold text-status-error">
                  Delete Organization
                </h2>
                <p class="mb-4 font-mono text-sm text-secondary">
                  This action is irreversible. Type the organization slug{' '}
                  <span class="font-semibold text-primary">{orgSettings().slug}</span> to confirm.
                </p>

                <Show when={deleteError()}>
                  <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
                    {deleteError()}
                  </div>
                </Show>

                <div class="mb-4">
                  <input
                    type="text"
                    value={deleteSlugInput()}
                    onInput={e => setDeleteSlugInput(e.currentTarget.value)}
                    placeholder="Type the organization slug to confirm"
                    class="w-full rounded-md border border-default bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-red-400 focus:outline-none focus:ring-1 focus:ring-red-400"
                  />
                </div>

                <div class="flex justify-end gap-3">
                  <button
                    type="button"
                    onClick={() => setShowDeleteModal(false)}
                    class="rounded-md border border-default px-4 py-2 font-mono text-sm text-secondary transition-colors hover:text-primary"
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    disabled={!isDeleteConfirmed() || deleting()}
                    onClick={handleDeleteOrg}
                    class="rounded-md bg-red-600 px-4 py-2 font-mono text-sm font-semibold text-white transition-colors hover:bg-red-500 disabled:opacity-50"
                  >
                    {deleting() ? 'Deleting...' : 'Delete Organization'}
                  </button>
                </div>
              </div>
            </div>
          </Show>
        </div>
      </PlatformOnly>
    </>
  );
}
