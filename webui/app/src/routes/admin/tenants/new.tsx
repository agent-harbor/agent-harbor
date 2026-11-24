/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Create Tenant Page
 *
 * Form for creating a new tenant with validation.
 */

import { Title } from '@solidjs/meta';
import { useNavigate, A } from '@solidjs/router';
import { createSignal, Show } from 'solid-js';
import { adminApiClient, AdminApiError } from '~/services/admin/api';
import type { CreateTenantRequest } from '~/services/admin/types';

export default function CreateTenantPage() {
  const navigate = useNavigate();

  const [name, setName] = createSignal('');
  const [slug, setSlug] = createSignal('');
  const [submitting, setSubmitting] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  /**
   * Auto-generate slug from name.
   */
  function generateSlug(name: string): string {
    return name
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '')
      .substring(0, 64);
  }

  /**
   * Handle name input and auto-generate slug.
   */
  function handleNameInput(value: string) {
    // Compare slug against the old name's auto-generated value before updating
    const previousAutoSlug = generateSlug(name());
    setName(value);
    // Only auto-generate slug if it hasn't been manually edited
    if (slug() === '' || slug() === previousAutoSlug) {
      setSlug(generateSlug(value));
    }
  }

  /**
   * Validate the form.
   */
  function validateForm(): string | null {
    const trimmedName = name().trim();
    const trimmedSlug = slug().trim();

    if (!trimmedName) {
      return 'Name is required';
    }

    if (trimmedName.length > 255) {
      return 'Name must be 255 characters or less';
    }

    if (!trimmedSlug) {
      return 'Slug is required';
    }

    if (trimmedSlug.length > 64) {
      return 'Slug must be 64 characters or less';
    }

    // Validate slug format: lowercase letters, numbers, and hyphens
    if (!/^[a-z][a-z0-9-]*[a-z0-9]$/.test(trimmedSlug) && !/^[a-z]$/.test(trimmedSlug)) {
      return 'Slug must start with a letter, contain only lowercase letters, numbers, and hyphens, and not end with a hyphen';
    }

    return null;
  }

  /**
   * Handle form submission.
   */
  async function handleSubmit(e: Event) {
    e.preventDefault();

    const validationError = validateForm();
    if (validationError) {
      setError(validationError);
      return;
    }

    setSubmitting(true);
    setError(null);

    try {
      const request: CreateTenantRequest = {
        name: name().trim(),
        slug: slug().trim(),
      };

      const tenant = await adminApiClient.createTenant(request);

      // Navigate to the new tenant's detail page
      navigate(`/admin/tenants/${tenant.id}`);
    } catch (err) {
      console.error('Failed to create tenant:', err);
      if (err instanceof AdminApiError) {
        if (err.status === 409) {
          setError(`A tenant with slug "${slug()}" already exists`);
        } else {
          setError(err.message);
        }
      } else {
        setError(err instanceof Error ? err.message : 'Failed to create tenant');
      }
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <>
      <Title>Create Tenant - Agent Harbor Admin</Title>

      <div class="space-y-6">
        {/* Breadcrumb */}
        <nav class="flex" aria-label="Breadcrumb">
          <ol class="inline-flex items-center space-x-1 md:space-x-3">
            <li class="inline-flex items-center">
              <A
                href="/admin"
                class="inline-flex items-center text-sm font-medium text-secondary hover:text-primary"
              >
                Admin
              </A>
            </li>
            <li>
              <div class="flex items-center">
                <svg
                  class="h-5 w-5 text-secondary"
                  fill="currentColor"
                  viewBox="0 0 20 20"
                  aria-hidden="true"
                >
                  <path
                    fill-rule="evenodd"
                    d="M7.293 14.707a1 1 0 010-1.414L10.586 10 7.293 6.707a1 1 0 011.414-1.414l4 4a1 1 0 010 1.414l-4 4a1 1 0 01-1.414 0z"
                    clip-rule="evenodd"
                  />
                </svg>
                <A
                  href="/admin/tenants"
                  class="ml-1 text-sm font-medium text-secondary hover:text-primary md:ml-2"
                >
                  Tenants
                </A>
              </div>
            </li>
            <li aria-current="page">
              <div class="flex items-center">
                <svg
                  class="h-5 w-5 text-secondary"
                  fill="currentColor"
                  viewBox="0 0 20 20"
                  aria-hidden="true"
                >
                  <path
                    fill-rule="evenodd"
                    d="M7.293 14.707a1 1 0 010-1.414L10.586 10 7.293 6.707a1 1 0 011.414-1.414l4 4a1 1 0 010 1.414l-4 4a1 1 0 01-1.414 0z"
                    clip-rule="evenodd"
                  />
                </svg>
                <span class="ml-1 text-sm font-medium text-primary md:ml-2">New Tenant</span>
              </div>
            </li>
          </ol>
        </nav>

        {/* Page Header */}
        <div>
          <h1 class="text-2xl font-bold text-heading">Create New Tenant</h1>
          <p class="mt-1 text-sm text-secondary">
            Add a new tenant organization to your Agent Harbor deployment.
          </p>
        </div>

        {/* Error Message */}
        <Show when={error()}>
          <div
            class="rounded-lg border border-status-error/40 bg-status-error/10 p-4 text-sm text-primary"
            role="alert"
          >
            {error()}
          </div>
        </Show>

        {/* Create Form */}
        <div class="rounded-lg border border-bdr bg-surface-overlay p-6 shadow-sm">
          <form onSubmit={handleSubmit} class="space-y-6">
            {/* Name Field */}
            <div>
              <label for="name" class="block text-sm font-medium text-primary">
                Organization Name <span class="text-status-error-text">*</span>
              </label>
              <input
                type="text"
                id="name"
                value={name()}
                onInput={e => handleNameInput(e.currentTarget.value)}
                placeholder="e.g., Acme Corporation"
                maxLength={255}
                required
                class="mt-1 block w-full rounded-md border border-bdr bg-surface-hover text-primary px-3 py-2 shadow-sm focus:border-brand focus:outline-none focus:ring-1 focus:ring-brand"
              />
              <p class="mt-1 text-xs text-secondary">
                The display name for this tenant organization.
              </p>
            </div>

            {/* Slug Field */}
            <div>
              <label for="slug" class="block text-sm font-medium text-primary">
                URL Slug <span class="text-status-error-text">*</span>
              </label>
              <input
                type="text"
                id="slug"
                value={slug()}
                onInput={e => setSlug(e.currentTarget.value.toLowerCase())}
                placeholder="e.g., acme-corp"
                maxLength={64}
                pattern="^[a-z]([a-z0-9-]*[a-z0-9])?$"
                required
                class="mt-1 block w-full rounded-md border border-bdr bg-surface-hover text-primary px-3 py-2 font-mono shadow-sm focus:border-brand focus:outline-none focus:ring-1 focus:ring-brand"
              />
              <p class="mt-1 text-xs text-secondary">
                A unique, URL-safe identifier. Use lowercase letters, numbers, and hyphens only.
              </p>
            </div>

            {/* Form Actions */}
            <div class="flex justify-end space-x-3 border-t border-bdr pt-6">
              <A
                href="/admin/tenants"
                class="rounded-md border border-bdr bg-surface-overlay px-4 py-2 text-sm font-medium text-primary hover:bg-surface-hover"
              >
                Cancel
              </A>
              <button
                type="submit"
                disabled={submitting()}
                class="inline-flex items-center rounded-md bg-brand px-4 py-2 text-sm font-medium text-black hover:bg-brand-hover focus:outline-none focus:ring-2 focus:ring-brand focus:ring-offset-2 disabled:opacity-50"
              >
                <Show when={submitting()}>
                  <div class="mr-2 h-4 w-4 animate-spin rounded-full border-2 border-white border-t-transparent" />
                </Show>
                {submitting() ? 'Creating...' : 'Create Tenant'}
              </button>
            </div>
          </form>
        </div>
      </div>
    </>
  );
}
