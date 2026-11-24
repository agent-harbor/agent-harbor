/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The admin executor fleet page (`/admin/executors`): every customer's
 * executors with their machine class, OS, region, status and uptime. The page
 * is the platform's, through the `@agent-harbor/platform-contract/admin` seam
 * (without the platform submodule, the contract's notice), over the admin
 * calls it is given.
 */

import type { JSX } from 'solid-js';
import { FleetPage } from '@agent-harbor/platform-contract/admin';

import type { AdminPlatformApi } from './platform-services';

export function ExecutorFleetPageView(props: { api: AdminPlatformApi }): JSX.Element {
  return <FleetPage api={props.api} />;
}
