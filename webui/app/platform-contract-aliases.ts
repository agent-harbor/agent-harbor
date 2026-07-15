/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Resolve commercial platform-contract aliases one source file at a time.
 *
 * The platform submodule may legitimately lag the product shell while a new
 * commercial feature is still unpublished. Treating one old platform file as
 * proof that every newer feature exists makes those partial checkouts fail at
 * bundle time. Each missing implementation must instead keep using the
 * always-present open-source contract fallback.
 */

import { existsSync } from 'node:fs';
import { resolve } from 'node:path';

export interface PlatformContractAlias {
  find: string;
  replacement: string;
}

type PathExists = (path: string) => boolean;

const PLATFORM_CONTRACT_COMPONENTS = [
  ['auth', 'auth/index.ts'],
  ['onboarding', 'onboarding/index.ts'],
  ['team', 'team/index.ts'],
  ['subscription', 'subscription/index.ts'],
  ['marketplace', 'marketplace/index.ts'],
  ['billing', 'billing/index.ts'],
  ['usage', 'usage/index.ts'],
  ['executors', 'executors/index.ts'],
  ['settings', 'settings/index.ts'],
  ['admin', 'admin/index.ts'],
] as const;

const PLATFORM_CONTRACT_VIEWMODELS = [
  'auth-vm',
  'team-vm',
  'billing-vm',
  'subscription-vm',
  'marketplace-vm',
  'onboarding-vm',
  'executors-vm',
  'org-settings-vm',
  'usage-vm',
  'admin-customers-vm',
  'admin-revenue-vm',
  'device-verification-vm',
  'security-vm',
] as const;

export function platformSourceExists(
  platformSourceRoot: string,
  relativePath: string,
  pathExists: PathExists = existsSync,
): boolean {
  return pathExists(resolve(platformSourceRoot, relativePath));
}

export function createPlatformContractAliases(
  platformSourceRoot: string,
  pathExists: PathExists = existsSync,
): PlatformContractAlias[] {
  const componentAliases = PLATFORM_CONTRACT_COMPONENTS.flatMap(([subpath, relativePath]) =>
    platformSourceExists(platformSourceRoot, relativePath, pathExists)
      ? [
          {
            find: `@agent-harbor/platform-contract/${subpath}`,
            replacement: resolve(platformSourceRoot, relativePath),
          },
        ]
      : [],
  );

  const viewmodelAliases = PLATFORM_CONTRACT_VIEWMODELS.flatMap(name => {
    const relativePath = `viewmodel/${name}.ts`;
    return platformSourceExists(platformSourceRoot, relativePath, pathExists)
      ? [
          {
            find: `@agent-harbor/platform-contract/viewmodel/${name}`,
            replacement: resolve(platformSourceRoot, relativePath),
          },
        ]
      : [];
  });

  return [...componentAliases, ...viewmodelAliases];
}
