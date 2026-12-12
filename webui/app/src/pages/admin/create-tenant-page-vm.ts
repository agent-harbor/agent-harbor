/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The create-tenant page's ViewModel (`/admin/tenants/new`, WTA-AREQ4): the
 * name and slug (the slug follows the name until it is edited), the
 * validation, and creating the tenant through the admin API, then opening
 * it. A slug that is taken (409) says so.
 */

import { createSignal, type Accessor } from 'solid-js';

import { format, t, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';

import type { AdminApi } from '../../services/admin/context';

/** The slug a name suggests: lowercase, hyphenated, at most 64 characters. */
export function slugFromName(name: string): string {
  return name
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, '-')
    .replace(/^-|-$/g, '')
    .substring(0, 64);
}

/** Why the name and slug cannot be submitted, or null. */
export function validateTenant(name: string, slug: string): string | null {
  const invalid = tenantValidationMessage(name, slug);
  return invalid === null ? null : format(invalid);
}

/** `validateTenant`'s reason as a message, formatted by whoever shows it. */
function tenantValidationMessage(name: string, slug: string): Msg | null {
  const trimmedName = name.trim();
  const trimmedSlug = slug.trim();
  if (!trimmedName) return t`Name is required`;
  if (trimmedName.length > 255) return t`Name must be 255 characters or less`;
  if (!trimmedSlug) return t`Slug is required`;
  if (trimmedSlug.length > 64) return t`Slug must be 64 characters or less`;
  // Lowercase letters, numbers and hyphens, starting with a letter.
  if (!/^[a-z][a-z0-9-]*[a-z0-9]$/.test(trimmedSlug) && !/^[a-z]$/.test(trimmedSlug)) {
    return t`Slug must start with a letter, contain only lowercase letters, numbers, and hyphens, and not end with a hyphen`;
  }
  return null;
}

export interface CreateTenantPageVM {
  name: Accessor<string>;
  slug: Accessor<string>;
  submitting: Accessor<boolean>;
  error: Accessor<string | null>;
  setName: (value: string) => void;
  setSlug: (value: string) => void;
  submit: () => Promise<void>;
}

export function createCreateTenantPageVM(
  api: Pick<AdminApi, 'createTenant'>,
  options: { navigate: (path: string) => void },
): CreateTenantPageVM {
  const [name, setNameSignal] = createSignal('');
  const [slug, setSlugSignal] = createSignal('');
  const [submitting, setSubmitting] = createSignal(false);
  // Held as a message and formatted when read, so a locale change re-renders
  // it; a server's own error text is carried verbatim.
  const [error, setError] = createSignal<Msg | null>(null);

  return {
    name,
    slug,
    submitting,
    error: () => {
      const current = error();
      return current === null ? null : format(current);
    },
    setName: value => {
      // The slug follows the name until it is edited.
      const previousAutoSlug = slugFromName(name());
      setNameSignal(value);
      if (slug() === '' || slug() === previousAutoSlug) setSlugSignal(slugFromName(value));
    },
    setSlug: value => setSlugSignal(value.toLowerCase()),
    submit: async () => {
      const invalid = tenantValidationMessage(name(), slug());
      if (invalid) {
        setError(invalid);
        return;
      }
      setSubmitting(true);
      setError(null);
      try {
        const tenant = await api.createTenant({ name: name().trim(), slug: slug().trim() });
        options.navigate(`/admin/tenants/${tenant.id}`);
      } catch (err) {
        console.error('Failed to create tenant:', err);
        const status = (err as { status?: unknown } | null)?.status;
        const taken = slug();
        setError(
          status === 409
            ? t({
                comment: 'taken is the URL slug the operator typed.',
              })`A tenant with slug "${taken}" already exists`
            : err instanceof Error
              ? verbatim(err.message)
              : t`Failed to create tenant`,
        );
      } finally {
        setSubmitting(false);
      }
    },
  };
}
