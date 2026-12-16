// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The l10n plugin is registered in webui/shared's build and tests
 * (vite.config.ts; specs/Localization.md § WebUI): a source-text message here
 * compiles, where without the plugin `t` throws "not compiled". The runtime is
 * imported relatively, as webui/shared code does.
 */

import { describe, expect, it } from 'vitest';

import { format, t, tn } from '../l10n';

describe('l10n plugin in webui/shared', () => {
  it('compiles t`…`, t({ ctx })`…` and tn(…) in this package', () => {
    const count = 3;
    expect(format(t`Save draft`)).toBe('Save draft');
    expect(format(t({ ctx: 'verb', comment: 'A button' })`Open`)).toBe('Open');
    expect(format(tn('{$count} file', '{$count} files', { count }, { comment: 'A counter' }))).toBe(
      '3 files',
    );
  });

  it('keeps English numbers as today: no grouping unless the message asks for :number', () => {
    // A bare number placeholder renders as the template literal did
    // (l10n-web-cdef's finding: messageformat would print "5,234").
    const ms = 5234;
    expect(format(t`waiting ${ms} ms`)).toBe('waiting 5234 ms');
    const count = 1234;
    expect(format(tn('{$count} file', '{$count} files', { count }))).toBe('1234 files');
    const one = 1;
    expect(format(tn('{$one} file', '{$one} files', { one }))).toBe('1 file');
  });
});
