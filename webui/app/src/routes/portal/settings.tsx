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
      return 'bg-gray-800 text-gray-400 border-gray-600';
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
      // Clear success after 3 seconds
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
      // Redirect to landing page after deletion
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
          {/* Header */}
          <div class="mb-6">
            <h1 class="font-mono text-2xl font-bold text-gray-200">Organization Settings</h1>
            <p class="mt-1 font-mono text-sm text-gray-400">
              Manage your organization's details and preferences
            </p>
          </div>

          {/* Action error */}
          <Show when={actionError()}>
            <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-red-400">
              {actionError()}
            </div>
          </Show>

          {/* Organization Info Section */}
          <div class="mb-8 rounded-lg border border-gray-800 bg-[#0d1117] p-6">
            <h2 class="mb-4 font-mono text-lg font-semibold text-gray-200">
              Organization Information
            </h2>

            <form onSubmit={handleSaveName} class="space-y-4">
              {/* Organization Name */}
              <div>
                <label for="org-name" class="mb-1.5 block font-mono text-sm text-gray-200">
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
                    class="flex-1 rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 placeholder-gray-500 focus:border-cyan-400 focus:outline-none focus:ring-1 focus:ring-cyan-400"
                  />
                  <button
                    type="submit"
                    disabled={saving() || !isNameDirty()}
                    class="rounded-md bg-cyan-600 px-4 py-2 font-mono text-sm font-semibold text-white transition-colors hover:bg-cyan-500 disabled:opacity-50"
                  >
                    {saving() ? 'Saving...' : 'Save'}
                  </button>
                </div>
                <Show when={nameError()}>
                  <p class="mt-1 font-mono text-xs text-red-400">{nameError()}</p>
                </Show>
                <Show when={saveSuccess()}>
                  <p class="mt-1 font-mono text-xs text-green-400">Organization name updated</p>
                </Show>
              </div>

              {/* Slug (read-only) */}
              <div>
                <label class="mb-1.5 block font-mono text-sm text-gray-200">Slug</label>
                <div class="rounded-md border border-gray-700 bg-gray-900/50 px-3 py-2 font-mono text-sm text-gray-400">
                  {orgSettings().slug}
                </div>
              </div>

              {/* Plan */}
              <div>
                <label class="mb-1.5 block font-mono text-sm text-gray-200">Current Plan</label>
                <span
                  class={`inline-block rounded border px-2.5 py-1 font-mono text-xs font-semibold capitalize ${planBadgeClasses(orgSettings().plan)}`}
                >
                  {orgSettings().plan}
                </span>
              </div>

              {/* Created date */}
              <div>
                <p class="font-mono text-sm text-gray-400">
                  {formatOrgCreatedDate(orgSettings().createdAt)}
                </p>
              </div>
            </form>
          </div>

          {/* Danger Zone */}
          <div class="rounded-lg border-2 border-red-800 bg-[#0d1117] p-6">
            <h2 class="mb-2 font-mono text-lg font-semibold text-red-400">Danger Zone</h2>
            <p class="mb-4 font-mono text-sm text-gray-400">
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
              class="rounded-md border border-red-700 bg-red-900/20 px-4 py-2 font-mono text-sm font-semibold text-red-400 transition-colors hover:bg-red-900/40 hover:text-red-300"
            >
              Delete Organization
            </button>
          </div>

          {/* Delete Confirmation Modal */}
          <Show when={showDeleteModal()}>
            <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
              <div class="w-full max-w-md rounded-lg border border-gray-800 bg-[#0d1117] p-6">
                <h2 class="mb-2 font-mono text-lg font-bold text-red-400">Delete Organization</h2>
                <p class="mb-4 font-mono text-sm text-gray-400">
                  This action is irreversible. Type the organization slug{' '}
                  <span class="font-semibold text-gray-200">{orgSettings().slug}</span> to confirm.
                </p>

                <Show when={deleteError()}>
                  <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-red-400">
                    {deleteError()}
                  </div>
                </Show>

                <div class="mb-4">
                  <input
                    type="text"
                    value={deleteSlugInput()}
                    onInput={e => setDeleteSlugInput(e.currentTarget.value)}
                    placeholder="Type the organization slug to confirm"
                    class="w-full rounded-md border border-gray-700 bg-gray-900 px-3 py-2 font-mono text-sm text-gray-200 placeholder-gray-500 focus:border-red-400 focus:outline-none focus:ring-1 focus:ring-red-400"
                  />
                </div>

                <div class="flex justify-end gap-3">
                  <button
                    type="button"
                    onClick={() => setShowDeleteModal(false)}
                    class="rounded-md border border-gray-700 px-4 py-2 font-mono text-sm text-gray-400 transition-colors hover:text-gray-200"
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
