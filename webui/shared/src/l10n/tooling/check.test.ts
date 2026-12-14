// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The catalog checker over PO trees (specs/Localization.md § Catalog checker;
 * L10N.T6 l10n_checker_rules): one passing fixture, one failing fixture per
 * rule, and for each rule the falsifying mutation of the milestone: with that
 * rule disabled, its fixture passes.
 */

import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

import { checkPoTree, type Rule } from './check';

const HEADER = 'msgid ""\nmsgstr ""\n"Content-Type: text/plain; charset=UTF-8\\n"\n';

const ENGLISH = `${HEADER}
msgctxt "id:fixture-greeting"
msgid "Hello, {$user}!"
msgstr ""

msgid "Open in VS Code"
msgstr ""

msgid "Agent Harbor"
msgstr ""
`;

const GERMAN = `${HEADER}
msgctxt "id:fixture-greeting"
msgid "Hello, {$user}!"
msgstr "Hallo, {$user}!"

msgid "Open in VS Code"
msgstr "In VS Code öffnen"

msgid "Agent Harbor"
msgstr "Agent Harbor"
`;

type Tree = Record<string, string>;

function write(tree: Tree): string {
  const root = mkdtempSync(join(tmpdir(), 'ah-l10n-check-'));
  for (const [path, text] of Object.entries(tree)) {
    mkdirSync(join(root, path, '..'), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  return root;
}

const base: Tree = {
  'en/fixture.po': ENGLISH,
  'en/other.po': `${HEADER}`,
  'de/fixture.po': GERMAN,
  'de/other.po': `${HEADER}`,
};

const failing: Record<Rule, Tree> = {
  1: { ...base, 'de/fixture.po': GERMAN.replace('"Hallo, {$user}!"', '"Hallo, {$user!"') },
  2: { ...base, 'de/fixture.po': GERMAN.replace('"Hallo, {$user}!"', '"Hallo, {$name}!"') },
  3: { ...base, 'de/fixture.po': GERMAN.replace('"In VS Code öffnen"', '"Open in VS Code"') },
  4: { 'en/fixture.po': ENGLISH, 'en/other.po': `${HEADER}`, 'de/fixture.po': GERMAN },
  5: { ...base, 'de/fixture.po': GERMAN.replace('"In VS Code öffnen"', '"Im Code-Editor öffnen"') },
  // Two English entries with one typed ID and different texts share a catalog ID.
  6: {
    ...base,
    'en/fixture.po': `${ENGLISH}\nmsgctxt "id:fixture-greeting"\nmsgid "Hi, {$user}!"\nmsgstr ""\n`,
  },
};

const options = (tree: string, rules?: ReadonlySet<Rule>) => ({
  tree,
  firstWave: ['de'],
  glossary: ['Agent Harbor', 'VS Code'],
  rules,
});

describe('l10n catalog checker', () => {
  it('passes a clean tree', () => {
    const root = write(base);
    expect(checkPoTree(options(root))).toEqual([]);
    rmSync(root, { recursive: true, force: true });
  });

  it('l10n_checker_rules', () => {
    for (const rule of [1, 2, 3, 4, 5, 6] as Rule[]) {
      const root = write(failing[rule]);
      const findings = checkPoTree(options(root));
      expect(
        findings.map(f => f.rule),
        `rule ${rule}: ${JSON.stringify(findings)}`,
      ).toContain(rule);
      // Falsifying mutation: with this rule disabled, its fixture passes.
      const others = new Set(([1, 2, 3, 4, 5, 6] as Rule[]).filter(r => r !== rule));
      expect(checkPoTree(options(root, others)), `rule ${rule} disabled`).toEqual([]);
      rmSync(root, { recursive: true, force: true });
    }
  });

  it('rule 1 holds a typed ID outside its namespace', () => {
    const root = write({
      ...base,
      'en/fixture.po': ENGLISH.replace(
        'msgid "Agent Harbor"',
        'msgctxt "id:other-name"\nmsgid "Agent Harbor"',
      ),
    });
    const findings = checkPoTree(options(root));
    expect(findings.some(f => f.rule === 1 && f.message.includes('other-name'))).toBe(true);
    rmSync(root, { recursive: true, force: true });
  });

  it('honours the same-as-source marker', () => {
    const marked = GERMAN.replace(
      'msgid "Open in VS Code"\nmsgstr "In VS Code öffnen"',
      '#. l10n: same-as-source\nmsgid "Open in VS Code"\nmsgstr "Open in VS Code"',
    );
    const root = write({ ...base, 'de/fixture.po': marked });
    expect(checkPoTree(options(root))).toEqual([]);
    rmSync(root, { recursive: true, force: true });
  });

  it('counts a fuzzy translation as missing', () => {
    const fuzzy = GERMAN.replace('msgid "Open in VS Code"', '#, fuzzy\nmsgid "Open in VS Code"');
    const root = write({ ...base, 'de/fixture.po': fuzzy });
    expect(checkPoTree(options(root)).map(f => f.rule)).toEqual([3]);
    rmSync(root, { recursive: true, force: true });
  });

  it("takes a namespace's literals as English from its template (fleet-review-2, 4e M3)", () => {
    // en/ holds only the typed ID; the literal lives in the template.
    const typedOnly = `${HEADER}\nmsgctxt "id:fixture-greeting"\nmsgid "Hello, {$user}!"\nmsgstr ""\n`;
    // The template repeats en's typed ID and holds a literal with an explicit
    // id, which exists only here (review-l10n-ah-extract-fixes).
    const template = `${HEADER}\nmsgctxt "id:fixture-greeting"\nmsgid "Hello, {$user}!"\nmsgstr ""\n\nmsgctxt "id:fixture-save-label"\nmsgid "Save"\nmsgstr ""\n\nmsgid "Open in VS Code"\nmsgstr ""\n\nmsgid "Agent Harbor"\nmsgstr ""\n`;
    const withExplicit = `${GERMAN}\nmsgctxt "id:fixture-save-label"\nmsgid "Save"\nmsgstr "Speichern"\n`;
    const tree: Tree = {
      'en/fixture.po': typedOnly,
      'templates/fixture.pot': template,
      'en/other.po': `${HEADER}`,
      'de/fixture.po': withExplicit,
      'de/other.po': `${HEADER}`,
    };
    const root = write(tree);
    expect(checkPoTree(options(root))).toEqual([]);
    rmSync(root, { recursive: true, force: true });
    // The explicit-id literal is English: a locale that lacks it misses it (rule 3).
    const missing = write({ ...tree, 'de/fixture.po': GERMAN });
    const findings = checkPoTree(options(missing));
    expect(findings.map(f => f.rule)).toEqual([3]);
    expect(findings[0]?.message).toContain('fixture-save-label');
    rmSync(missing, { recursive: true, force: true });
    // Negative control: without the template the same German is reported (rule 2).
    const { ['templates/fixture.pot']: _template, ...withoutTemplate } = tree;
    const bare = write(withoutTemplate);
    expect(checkPoTree(options(bare)).map(f => f.rule)).toContain(2);
    rmSync(bare, { recursive: true, force: true });
  });
});
