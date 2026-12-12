// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The literal-string rule (specs/Localization.md § Source-code checks; L10N.T6
 * l10n_lint_literal_strings): it reports JSX text and a literal aria-label in a
 * file that imports the runtime, a msg.<namespace> typed ID outside the file's
 * namespace, and nothing in a file that does not import it.
 */

import { readFileSync } from 'node:fs';
import { join } from 'node:path';

import * as tsParser from '@typescript-eslint/parser';
import { Linter } from 'eslint';
import { describe, expect, it } from 'vitest';

import { l10nEslintPlugin, namespaceOfPath, repoRoot } from './eslint-literal-strings.mjs';
import { namespaceOf } from './plugin';

const IMPORT = "import { format, msg, t } from '@agent-harbor/webui-shared/l10n';\n";

/** Rule findings for `code` at the repository-relative `file`. */
function lint(code: string, file: string, everyFile = false): { rule: string; message: string }[] {
  const linter = new Linter({ configType: 'flat', cwd: '/' });
  const messages = linter.verify(
    code,
    [
      {
        files: ['**/*.tsx', '**/*.ts'],
        languageOptions: {
          parser: tsParser,
          parserOptions: { ecmaFeatures: { jsx: true }, sourceType: 'module' },
        },
        plugins: { 'ah-l10n': l10nEslintPlugin },
        rules: { 'ah-l10n/literal-strings': ['error', { everyFile }] },
      },
    ],
    join(repoRoot, file),
  );
  const fatal = messages.find(m => m.fatal || m.ruleId === null);
  if (fatal) throw new Error(fatal.message);
  return messages.map(m => ({ rule: m.ruleId ?? '', message: m.message }));
}

const AREA = 'webui/app/src/components/task-details/fixture.tsx';

describe('l10n literal-string rule', () => {
  it('l10n_lint_literal_strings', () => {
    const offending = `${IMPORT}
export const A = () => (
  <section title="Task details">
    <h1>Save draft</h1>
    <button aria-label={'Close the panel'}>{'Close'}</button>
    <input placeholder={\`Search tasks\`} />
    <p>{format(msg.taskDetails.saveStatusSaved())}</p>
    <p>{format(msg.settings.themeLabel())}</p>
  </section>
);
`;
    const findings = lint(offending, AREA);
    const messages = findings.map(f => f.message).join('\n');
    expect(findings.every(f => f.rule === 'ah-l10n/literal-strings')).toBe(true);
    // JSX text, a string child, three user-facing attributes, one foreign namespace.
    expect(messages).toContain('"Save draft"');
    expect(messages).toContain('"Close"');
    expect(messages).toContain('The title attribute "Task details"');
    expect(messages).toContain('The aria-label attribute "Close the panel"');
    expect(messages).toContain('The placeholder attribute "Search tasks"');
    expect(messages).toContain(
      "msg.settings is the settings namespace's; this file is in task-details",
    );
    expect(findings).toHaveLength(6);

    // The same file without the import: the rule is off for it.
    expect(
      lint(offending.replace(IMPORT, "import { format, msg } from './elsewhere';\n"), AREA),
    ).toEqual([]);
  });

  it('passes localized text, code and attributes nobody reads', () => {
    const clean = `${IMPORT}
export const B = (props: { name: string }) => (
  <section title={format(t\`Task details\`)} class="flex gap-2" data-testid="task-details">
    <h1>{format(t\`Save draft\`)}</h1>
    <p>{props.name} · 42 — {'…'} {' '}</p>
    <p>{format(msg.taskDetails.saveStatusSaved())}</p>
  </section>
);
`;
    expect(lint(clean, AREA)).toEqual([]);
  });

  it('checks a file that does not import the runtime under everyFile (the count script)', () => {
    const plain = "export const C = () => <h1 title='Logs'>Agent activity</h1>;\n";
    expect(lint(plain, AREA)).toEqual([]);
    expect(lint(plain, AREA, true)).toHaveLength(2);
  });

  it("agrees with the plugin's namespace lookup on every prefix of the map", () => {
    const map = JSON.parse(readFileSync(join(repoRoot, 'webui/l10n/namespaces.json'), 'utf8'));
    const paths = [
      ...Object.values(map.namespaces as Record<string, string[]>).flatMap(prefixes =>
        prefixes.flatMap(p => [p, `${p}/x.tsx`, `${p}.test.tsx`]),
      ),
      ...map.excluded.map((p: string) => `${p}/x.tsx`),
      `${map.default.root}/somewhere/else.tsx`,
      'electron-app/src/main.ts',
    ];
    // Vacuity guard: the map has namespaces to compare.
    expect(paths.length).toBeGreaterThan(10);
    for (const path of paths) expect(namespaceOfPath(map, path), path).toBe(namespaceOf(map, path));
  });
});
