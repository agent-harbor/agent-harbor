/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The usage page's ViewModel (`/portal/usage`, M9; WTA-AREQ4): an
 * organization page that is the platform's, plus whether the deployment
 * bills (with billing, the platform's usage page; without, the core view).
 */

import type { Accessor } from 'solid-js';
import type { UsageApi } from '@agent-harbor/platform-contract/usage';

import { createOrgPlatformPageVM, type OrgPlatformPageVM } from './org-platform-page-vm';

export interface UsagePageVM extends OrgPlatformPageVM<UsageApi> {
  billing: Accessor<boolean>;
}

export function createUsagePageVM(
  api: UsageApi,
  options: { orgId: Accessor<string>; billing: Accessor<boolean> },
): UsagePageVM {
  return { ...createOrgPlatformPageVM(api, { orgId: options.orgId }), billing: options.billing };
}
