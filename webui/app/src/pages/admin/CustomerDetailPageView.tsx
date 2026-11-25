/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One customer organization's admin page (`/admin/customers/<orgId>`): its
 * members, subscription and recent invoices. The page is the platform's,
 * through the `@agent-harbor/platform-contract/admin` seam (without the
 * platform submodule, the contract's notice), over the admin calls it is
 * given.
 */

import type { JSX } from 'solid-js';
import { CustomerDetailPage } from '@agent-harbor/platform-contract/admin';

import type { AdminPlatformApi } from './platform-services';

export function CustomerDetailPageView(props: {
  api: AdminPlatformApi;
  orgId: string;
}): JSX.Element {
  return <CustomerDetailPage api={props.api} orgId={props.orgId} />;
}
