// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The TypeScript leg of `just l10n-extract` over a fixture tree
 * (specs/Localization.md § Message API, "Extraction"; L10N.T6
 * l10n_extract_and_merge): the template holds every literal and typed ID with
 * the build's catalog IDs, a locale's catalog keeps its translations, carries
 * a reworded literal's as fuzzy and keeps a vanished one as obsolete, --check
 * writes nothing, and the msg typings carry each message's arguments.
 */

import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { describe, expect, it } from 'vitest';

import { extractWebui, MSG_TYPES_PATH } from './extract';
import { compilePo, parsePo } from './po';
import { KeyRegistry, transformSource } from './transform';

const SOURCE = [
  'const user = "Ana"; const count = 2;',
  'export const a = t`Save draft`;',
  'export const b = t({ ctx: "verb", comment: "A button" })`Open`;',
  'export const c = tn("{$count} file", "{$count} files", { count });',
  'export const d = t({ id: "fixture-save-label" })`Save`;',
  'export const e = t`${user} replied`;',
  '',
].join('\n');

function fixtureRoot(): string {
  const root = mkdtempSync(join(tmpdir(), 'ah-l10n-extract-'));
  const tree = join(root, 'webui', 'l10n');
  for (const dir of ['en', 'de', 'templates']) mkdirSync(join(tree, dir), { recursive: true });
  writeFileSync(
    join(tree, 'namespaces.json'),
    JSON.stringify({
      namespaces: { fixture: ['webui/app/src/components/fixture'] },
      default: { namespace: 'app', root: 'webui/app/src' },
      excluded: [],
    }),
  );
  writeFileSync(
    join(tree, 'en', 'fixture.po'),
    'msgctxt "id:fixture-greeting"\nmsgid "Hello, {$user}!"\nmsgstr ""\n',
  );
  mkdirSync(join(root, 'webui/app/src/components/fixture'), { recursive: true });
  writeFileSync(join(root, 'webui/app/src/components/fixture/editor.tsx'), SOURCE);
  return root;
}

describe('l10n extraction (TypeScript)', () => {
  it('l10n_extract_and_merge', () => {
    const root = fixtureRoot();
    const file = join(root, 'webui/app/src/components/fixture/editor.tsx');
    // The catalog IDs the build gives these literals.
    const built = transformSource(SOURCE, 'editor.tsx', 'fixture', new KeyRegistry()).literals.map(
      l => l.id,
    );

    // A German catalog with a translation of the first literal.
    writeFileSync(
      join(root, 'webui/l10n/de/fixture.po'),
      'msgid "Save draft"\nmsgstr "Entwurf speichern"\n\nmsgid "Gone"\nmsgstr "Weg"\n',
    );
    // --check before any extraction: everything is stale, nothing is written.
    const stale = extractWebui({ root, check: true });
    expect(stale).toContain('webui/l10n/templates/fixture.pot');
    expect(stale).toContain(MSG_TYPES_PATH);
    expect(() => readFileSync(join(root, 'webui/l10n/templates/fixture.pot'))).toThrow();

    extractWebui({ root });
    const template = parsePo(readFileSync(join(root, 'webui/l10n/templates/fixture.pot'), 'utf8'));
    const ids = template
      .filter(e => e.id !== '' || e.ctx !== undefined)
      .map(e => ({ ...e, str: 'x' }));
    // Every literal and the typed ID, under the build's own catalog IDs.
    const compiled = Object.keys(compilePo(ids));
    for (const id of built) expect(compiled).toContain(id);
    expect(compiled).toContain('fixture-greeting');
    expect(compiled).toHaveLength(built.length + 1);
    const open = template.find(e => e.id === 'Open')!;
    expect(open.ctx).toBe('verb');
    expect(open.comments).toEqual(['A button']);
    expect(open.references[0]).toMatch(/^webui\/app\/src\/components\/fixture\/editor\.tsx:\d+$/);

    // German: the translation is kept, the vanished message is obsolete.
    const de = () => parsePo(readFileSync(join(root, 'webui/l10n/de/fixture.po'), 'utf8'));
    expect(de().find(e => e.id === 'Save draft')?.str).toBe('Entwurf speichern');
    expect(de().find(e => e.obsolete?.some(l => l.includes('"Gone"')))).toBeDefined();
    // Idempotent: a second run, and --check, find nothing to do.
    expect(extractWebui({ root })).toEqual([]);
    expect(extractWebui({ root, check: true })).toEqual([]);

    // A reworded literal carries its translation as fuzzy, with the old msgid.
    writeFileSync(file, SOURCE.replace('t`Save draft`', 't`Save the draft`'));
    expect(extractWebui({ root, check: true })).toContain('webui/l10n/de/fixture.po');
    extractWebui({ root });
    const moved = de().find(e => e.id === 'Save the draft')!;
    expect(moved.str).toBe('Entwurf speichern');
    expect(moved.flags).toContain('fuzzy');
    expect(moved.previous).toBe('Save draft');
    // Fuzzy entries are not shown: English renders until a translator confirms.
    expect(Object.values(compilePo(de()))).not.toContain('Entwurf speichern');

    // The msg typings carry the licence block the SPDX hook would add, so the
    // committed file is what --check regenerates (l10n-web-gb's finding).
    expect(
      readFileSync(join(root, MSG_TYPES_PATH), 'utf8').startsWith(
        '/**\n * Copyright 2026 Schelling Point Labs Inc\n * SPDX-License-Identifier: AGPL-3.0-only\n */\n',
      ),
    ).toBe(true);
    // The msg typings: the typed ID with its own argument.
    expect(readFileSync(join(root, MSG_TYPES_PATH), 'utf8')).toContain(
      '"greeting": (args: { readonly "user": unknown }) => Msg;',
    );
    rmSync(root, { recursive: true, force: true });
  });

  it("marks a typed ID's translation fuzzy when its English changes; merges comments (4e M2)", () => {
    const root = fixtureRoot();
    const en = join(root, 'webui/l10n/en/fixture.po');
    // Two call sites of one literal, each with its own translator comment.
    writeFileSync(
      join(root, 'webui/app/src/components/fixture/editor.tsx'),
      'export const a = t({ comment: "A button" })`Save draft`;\nexport const b = t({ comment: "A menu item" })`Save draft`;\n',
    );
    writeFileSync(
      join(root, 'webui/l10n/de/fixture.po'),
      'msgctxt "id:fixture-greeting"\nmsgid "Hello, {$user}!"\nmsgstr "Hallo, {$user}!"\n',
    );
    extractWebui({ root });
    const template = parsePo(readFileSync(join(root, 'webui/l10n/templates/fixture.pot'), 'utf8'));
    expect(template.find(e => e.id === 'Save draft')?.comments).toEqual([
      'A button',
      'A menu item',
    ]);
    const greeting = () =>
      parsePo(readFileSync(join(root, 'webui/l10n/de/fixture.po'), 'utf8')).find(
        e => e.ctx === 'id:fixture-greeting',
      )!;
    // Negative control: unchanged English stays confirmed.
    expect(greeting().flags).not.toContain('fuzzy');
    // The typed ID's English changes; its ID does not.
    writeFileSync(en, 'msgctxt "id:fixture-greeting"\nmsgid "Hi, {$user}!"\nmsgstr ""\n');
    extractWebui({ root });
    expect(greeting()).toMatchObject({
      id: 'Hi, {$user}!',
      str: 'Hallo, {$user}!',
      previous: 'Hello, {$user}!',
    });
    expect(greeting().flags).toContain('fuzzy');
    // A second rewording keeps the English the translation was made for.
    writeFileSync(en, 'msgctxt "id:fixture-greeting"\nmsgid "Hey, {$user}!"\nmsgstr ""\n');
    extractWebui({ root });
    expect(greeting()).toMatchObject({ id: 'Hey, {$user}!', previous: 'Hello, {$user}!' });
    expect(greeting().flags).toContain('fuzzy');
    // Back to that English: the translation is confirmed again.
    writeFileSync(en, 'msgctxt "id:fixture-greeting"\nmsgid "Hello, {$user}!"\nmsgstr ""\n');
    extractWebui({ root });
    expect(greeting().flags).not.toContain('fuzzy');
    expect(greeting().previous).toBeUndefined();
    rmSync(root, { recursive: true, force: true });
  });
});
