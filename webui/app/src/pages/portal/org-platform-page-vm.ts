/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ViewModel of an organization's portal page that is the platform's
 * (organization settings, members, teams, organization & people;
 * WTA-AREQ4): the platform-contract page's calls and the viewer's
 * organization (empty when they belong to none).
 */

import type { Accessor } from 'solid-js';

export interface OrgPlatformPageVM<Api> {
  api: Api;
  orgId: Accessor<string>;
}

export function createOrgPlatformPageVM<Api>(
  api: Api,
  options: { orgId: Accessor<string> },
): OrgPlatformPageVM<Api> {
  return { api, orgId: options.orgId };
}
