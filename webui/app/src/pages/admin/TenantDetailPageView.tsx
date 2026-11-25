/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One tenant's admin page (`/admin/tenants/<id>`): its name, slug, status and
 * settings, with links to its quotas, API keys and usage. The page reads the
 * admin API through `AdminApiProvider` (a story fills it with
 * `stand-ins/admin.ts`).
 */

import type { JSX } from 'solid-js';

import { TenantDetail } from '../../components/admin';

export function TenantDetailPageView(props: { tenantId: string }): JSX.Element {
  return <TenantDetail tenantId={props.tenantId} />;
}
