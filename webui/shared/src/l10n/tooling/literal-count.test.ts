// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The count behind `just l10n-literal-count`, an extraction task's acceptance
 * check (specs/Localization.md § Source-code checks): it counts every file of
 * an area, including one that renders text and does not import the runtime,
 * and leaves tests and stories out.
 */

import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { describe, expect, it } from 'vitest';

import { countFile, sources } from './literal-count';

describe('l10n literal count', () => {
  it('counts every file of an area, imported or not, without tests or stories', () => {
    const area = mkdtempSync(join(tmpdir(), 'ah-l10n-count-'));
    mkdirSync(join(area, 'nested'));
    // Not extracted yet: renders text, no runtime import.
    writeFileSync(
      join(area, 'pending.tsx'),
      "export const P = () => <h1 title='Logs'>Agent activity</h1>;\n",
    );
    // Extracted: no literal left.
    writeFileSync(
      join(area, 'nested', 'done.tsx'),
      "import { format, t } from '@agent-harbor/webui-shared/l10n';\nexport const D = () => <h1>{format(t`Agent activity`)}</h1>;\n",
    );
    // Not counted.
    writeFileSync(join(area, 'pending.test.tsx'), 'export const T = () => <h1>Test only</h1>;\n');
    writeFileSync(
      join(area, 'pending.stories.tsx'),
      'export const S = () => <h1>Story only</h1>;\n',
    );

    const files: string[] = [];
    sources(area, files);
    expect(files.map(f => f.slice(area.length + 1))).toEqual(['nested/done.tsx', 'pending.tsx']);
    const [done, pending] = files.map(countFile);
    expect(done).toMatchObject({ count: 0, importsRuntime: true });
    expect(pending).toMatchObject({ count: 2, importsRuntime: false });
    expect(pending.findings.join('\n')).toContain('"Agent activity"');
    rmSync(area, { recursive: true, force: true });
  });
});
