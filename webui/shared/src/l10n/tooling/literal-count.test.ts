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

import { repoRoot } from './eslint-literal-strings.mjs';
import { countFile, namespaceSources, runCli, sources } from './literal-count';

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

  it('ignores inline eslint comments: they neither hide nor add a literal', () => {
    const dir = mkdtempSync(join(tmpdir(), 'ah-l10n-count-'));
    const file = join(dir, 'disabled.tsx');
    writeFileSync(
      file,
      [
        '/* eslint-disable */',
        '// eslint-disable-next-line some-plugin/unknown-rule',
        'export const X = () => <h1>Agent activity</h1>; // eslint-disable-line ah-l10n/literal-strings',
        '',
      ].join('\n'),
    );
    expect(countFile(file)).toMatchObject({ count: 1 });
    rmSync(dir, { recursive: true, force: true });
  });

  it('runs as the CLI: exit codes, output and usage errors', () => {
    const dir = mkdtempSync(join(tmpdir(), 'ah-l10n-count-'));
    writeFileSync(join(dir, 'a.tsx'), 'export const A = () => <p>One</p>;\n');
    writeFileSync(join(dir, 'b.tsx'), 'export const B = () => <p>{1}</p>;\n');
    let out = '';
    const sink = { write: (text: string) => (out += text) };
    expect(runCli([dir], sink)).toBe(0);
    expect(out).toContain('1  total in 1 files with literals, 2 scanned');
    expect(out).toContain('(does not import the runtime)');
    out = '';
    expect(runCli(['--max', '0', dir], sink)).toBe(1);
    expect(runCli(['--max', '1', dir], sink)).toBe(0);
    out = '';
    expect(runCli(['--json', dir], sink)).toBe(0);
    expect(JSON.parse(out)).toMatchObject({ total: 1, scanned: 2 });
    // Usage errors never pass: no path, a bad --max, a missing path.
    expect(runCli([], sink)).toBe(2);
    expect(runCli(['--max', 'x', dir], sink)).toBe(2);
    expect(runCli(['--max', '0', join(dir, 'missing')], sink)).toBe(2);
    rmSync(dir, { recursive: true, force: true });
  });

  it("counts a namespace by the map's own lookup (--namespace)", () => {
    const rel = (files: string[] | undefined) => (files ?? []).map(f => f.slice(repoRoot.length));
    const details = rel(namespaceSources('task-details'));
    // Both of the area's directories, and nothing else.
    expect(details.some(f => f.startsWith('webui/app/src/components/task-details/'))).toBe(true);
    expect(details.some(f => f.startsWith('webui/app/src/pages/task-details/'))).toBe(true);
    expect(
      details.every(f =>
        /^webui\/app\/src\/((components|pages)\/task-details\/|viewmodel\/)/.test(f),
      ),
    ).toBe(true);
    // A prefix also covers the file named after it: routes/portal.tsx.
    expect(rel(namespaceSources('portal'))).toContain('webui/app/src/routes/portal.tsx');
    // The default namespace leaves out other namespaces and excluded directories.
    const app = rel(namespaceSources('app'));
    expect(app.length).toBeGreaterThan(0);
    expect(app.some(f => f.includes('/task-details/') || f.includes('/architecture/'))).toBe(false);
    // View-models belong to the area that renders them (D-L10N-VIEWMODEL).
    expect(rel(namespaceSources('calls'))).toContain(
      'webui/app/src/viewmodel/llm-traffic-table.ts',
    );
    expect(rel(namespaceSources('portal'))).toContain(
      'webui/app/src/viewmodel/configure-credentials-vm.ts',
    );
    expect(rel(namespaceSources('app-shell'))).toContain('webui/app/src/viewmodel/org-chart-vm.ts');
    expect(app).toContain('webui/app/src/viewmodel/session-list-state-vm.ts');
    expect(app.some(f => f.includes('/viewmodel/llm-traffic'))).toBe(false);
    // The runtime itself is in no namespace.
    expect(rel(namespaceSources('shared')).some(f => f.startsWith('webui/shared/src/l10n/'))).toBe(
      false,
    );
    expect(namespaceSources('no-such-namespace')).toBeUndefined();
    const sink = { write: () => undefined };
    expect(runCli(['--namespace', 'no-such-namespace'], sink)).toBe(2);
  });
});
