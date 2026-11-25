/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What an organization's portal page shows a viewer who belongs to no
 * organization: the page's heading and why it is empty.
 */

import type { JSX } from 'solid-js';

export function NoOrganization(props: { title: string; testId?: string }): JSX.Element {
  return (
    <div class="max-w-2xl" data-testid={props.testId ?? 'portal-no-organization'}>
      <h2 class="text-xl font-semibold text-heading">{props.title}</h2>
      <p class="mt-2 text-sm text-secondary">You are not part of an organization yet.</p>
    </div>
  );
}
