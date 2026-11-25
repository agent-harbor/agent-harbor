/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin revenue dashboard (`/admin/revenue`): monthly recurring revenue,
 * customer counts and the seat and executor split. The page is the
 * platform's, through the `@agent-harbor/platform-contract/admin` seam
 * (without the platform submodule, the contract's notice), over the admin
 * calls it is given.
 */

import type { JSX } from 'solid-js';
import { RevenuePage } from '@agent-harbor/platform-contract/admin';

import type { AdminPlatformApi } from './platform-services';

export function RevenuePageView(props: { api: AdminPlatformApi }): JSX.Element {
  return <RevenuePage api={props.api} />;
}
