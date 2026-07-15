/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import { createPlatformContractAliases } from '../../../platform-contract-aliases';

describe('createPlatformContractAliases', () => {
  it('keeps contract fallbacks for features missing from a partial platform checkout', () => {
    const aliases = createPlatformContractAliases('/platform/src', path => {
      return (
        !path.endsWith('/marketplace/index.ts') && !path.endsWith('/viewmodel/marketplace-vm.ts')
      );
    });
    const aliasedImports = aliases.map(alias => alias.find);

    expect(aliasedImports).toContain('@agent-harbor/platform-contract/auth');
    expect(aliasedImports).toContain('@agent-harbor/platform-contract/viewmodel/auth-vm');
    expect(aliasedImports).not.toContain('@agent-harbor/platform-contract/marketplace');
    expect(aliasedImports).not.toContain(
      '@agent-harbor/platform-contract/viewmodel/marketplace-vm',
    );
  });

  it('returns no aliases when the platform source tree is absent', () => {
    expect(createPlatformContractAliases('/platform/src', () => false)).toEqual([]);
  });
});
