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

  it('finds literals in conditionals, logicals, templates and every text attribute', () => {
    const code = `${IMPORT}
export const E = (p: { busy: boolean; i: number; name?: string }) => (
  <section>
    <button>{p.busy ? 'Saving' : 'Save'}</button>
    <p>{p.name ?? 'Anonymous'}</p>
    <p>{p.busy && 'Please wait'}</p>
    <span aria-label={\`Comment on mark \${p.i + 1}\`} />
    <img alt="Agent avatar" />
    <option label="First choice" />
    <div aria-roledescription="carousel" />
    <EmptyState emptyMessage="No tasks yet" text="Nothing here" />
    <div text="not a DOM attribute" data-state={p.busy ? 'busy' : 'idle'} />
  </section>
);
`;
    const messages = lint(code, AREA).map(f => f.message);
    const joined = messages.join('\n');
    for (const text of [
      '"Saving"',
      '"Save"',
      '"Anonymous"',
      '"Please wait"',
      'The aria-label attribute "Comment on mark {…}"',
      'The alt attribute "Agent avatar"',
      'The label attribute "First choice"',
      'The aria-roledescription attribute "carousel"',
      'The emptyMessage attribute "No tasks yet"',
      'The text attribute "Nothing here"',
    ]) {
      expect(joined).toContain(text);
    }
    // A DOM element's unknown `text` and a data-* value are not reported.
    expect(joined).not.toContain('not a DOM attribute');
    expect(joined).not.toContain('"busy"');
    expect(messages).toHaveLength(10);
  });

  it("finds Solid's fallback text, attribute conditionals and the other ARIA text attributes", () => {
    const code = `${IMPORT}
export const F = (p: { ready: boolean; label?: string }) => (
  <section>
    <Show when={p.ready} fallback="Thinking">ok</Show>
    <Suspense fallback={'Loading the exchange…'}>{null}</Suspense>
    <button title={p.ready ? 'Ready' : 'Not ready'} aria-label={p.label ?? 'Go'} />
    <input aria-placeholder="Search" aria-valuetext={p.ready && 'Done'} />
    <div aria-description="Results update as you type" />
    <div fallback="not a component prop" />
  </section>
);
`;
    const joined = lint(code, AREA)
      .map(f => f.message)
      .join('\n');
    for (const text of [
      'The fallback attribute "Thinking"',
      'The fallback attribute "Loading the exchange…"',
      'The title attribute "Ready"',
      'The title attribute "Not ready"',
      'The aria-label attribute "Go"',
      'The aria-placeholder attribute "Search"',
      'The aria-valuetext attribute "Done"',
      'The aria-description attribute "Results update as you type"',
    ]) {
      expect(joined).toContain(text);
    }
    // On a DOM element `fallback` is not a text attribute.
    expect(joined).not.toContain('not a component prop');
  });

  it("recognises webui/shared's relative imports of the runtime", () => {
    const file = 'webui/shared/src/components/fixture/Card.tsx';
    const code = (from: string) =>
      `import { format, t } from '${from}';\nexport const C = () => <h1>Agent activity</h1>;\n`;
    expect(lint(code('../../l10n'), file)).toHaveLength(1);
    expect(lint(code('../../l10n/index'), file)).toHaveLength(1);
    // A relative import of something else does not turn the rule on.
    expect(lint(code('../../lib/format'), file)).toEqual([]);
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
