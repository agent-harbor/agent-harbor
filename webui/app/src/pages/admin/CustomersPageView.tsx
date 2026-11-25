/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin customers page (`/admin/customers`): every customer
 * organization with its plan, seats, revenue and executor spend. The page is
 * the platform's, through the `@agent-harbor/platform-contract/admin` seam
 * (without the platform submodule, the contract's notice), over the admin
 * calls it is given.
 */

import type { JSX } from 'solid-js';
import { CustomersPage } from '@agent-harbor/platform-contract/admin';

import type { AdminPlatformApi } from './platform-services';

export function CustomersPageView(props: { api: AdminPlatformApi }): JSX.Element {
  return <CustomersPage api={props.api} />;
}
