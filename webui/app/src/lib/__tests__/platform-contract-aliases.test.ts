/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import { createPlatformContractAliases } from '../../../platform-contract-aliases';

// Normalize a filesystem path to POSIX separators so `.endsWith('/foo/bar')`
// works uniformly on Windows (where `resolve()` returns `\`-separated paths)
// and on Unix. Without this the platform-contract mock predicate below
// silently returned `true` for every path on Windows because the trailing
// `/marketplace/index.ts` never matched `\marketplace\index.ts`.
const toPosix = (p: string) => p.replace(/\\/g, '/');

describe('createPlatformContractAliases', () => {
  it('keeps contract fallbacks for features missing from a partial platform checkout', () => {
    const aliases = createPlatformContractAliases('/platform/src', path => {
      const posix = toPosix(path);
      return (
        !posix.endsWith('/marketplace/index.ts') &&
        !posix.endsWith('/viewmodel/marketplace-vm.ts')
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
