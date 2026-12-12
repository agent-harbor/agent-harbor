// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * PO catalogs of MessageFormat 2 messages (specs/Localization.md § Message
 * format and message IDs, L10N-AREQ4): parsing, the catalog IDs of literals and
 * typed IDs, fuzzy entries left out of a compiled catalog, and writing back.
 */

import { describe, expect, it } from 'vitest';

import { compilePo, parsePo, writePo } from './po';

const de = `msgid ""
msgstr ""
"Language: de\\n"
"Content-Type: text/plain; charset=UTF-8\\n"
"X-L10N-Format: messageformat-2\\n"

#. A plain literal.
#: src/editor.tsx:12
msgid "Save draft"
msgstr "Entwurf speichern"

msgctxt "verb"
msgid "Open"
msgstr "Öffnen"

msgctxt "id:fixture-greeting"
msgid "Hello, {$user}!"
msgstr "Hallo, {$user}!"

#, fuzzy
#| msgid "Save the draft"
msgid "Save this draft"
msgstr "Diesen Entwurf speichern"

msgid "Not translated yet"
msgstr ""
`;

describe('l10n PO catalogs', () => {
  it('parses and compiles, leaving out fuzzy and untranslated entries', () => {
    const entries = parsePo(de, 'de.po');
    expect(entries).toHaveLength(6);
    const compiled = compilePo(entries);
    expect(compiled).toEqual({
      't-5hhb7sf69eyhk': 'Entwurf speichern',
      't-36zbbz93zg5k5': 'Öffnen',
      'fixture-greeting': 'Hallo, {$user}!',
    });
    // Vacuity guard: the fuzzy entry was parsed, with its flag and previous msgid.
    const fuzzy = entries.find(e => e.id === 'Save this draft')!;
    expect(fuzzy.flags).toContain('fuzzy');
    expect(fuzzy.previous).toBe('Save the draft');
  });

  it('writes back what it parsed', () => {
    expect(writePo('de', parsePo(de))).toBe(de);
  });

  it('refuses PO plural forms', () => {
    expect(() => parsePo('msgid "{$n} file"\nmsgid_plural "{$n} files"\nmsgstr[0] "x"\n')).toThrow(
      /\.match/,
    );
  });

  it('attaches a flag after a msgstr to the next entry, never the one above', () => {
    const entries = parsePo('msgid "A"\nmsgstr "a"\n#, fuzzy\nmsgid "B"\nmsgstr "b"\n');
    expect(entries.map(e => [e.id, e.flags])).toEqual([
      ['A', []],
      ['B', ['fuzzy']],
    ]);
    // So the unconfirmed B is left out and the confirmed A is kept.
    expect(Object.values(compilePo(entries))).toEqual(['a']);
  });

  it('refuses a repeated keyword and an unknown escape', () => {
    expect(() => parsePo('msgid "A"\nmsgid "B"\nmsgstr ""\n')).toThrow(/given twice/);
    expect(() => parsePo('msgid "A\\q"\nmsgstr ""\n')).toThrow(/unknown escape/);
  });

  it('keeps obsolete entries and writes a multi-line previous msgid with #| on each line', () => {
    const text = `${'msgid ""\nmsgstr ""\n"Language: de\\n"\n"Content-Type: text/plain; charset=UTF-8\\n"\n"X-L10N-Format: messageformat-2\\n"'}

#, fuzzy
#| msgid ""
#| "line one\\n"
#| "line two"
msgid "Line one"
msgstr "Zeile eins"

#~ msgid "Gone"
#~ msgstr "Weg"
`;
    const entries = parsePo(text);
    expect(entries.find(e => e.id === 'Line one')?.previous).toBe('line one\nline two');
    expect(writePo('de', entries)).toBe(text);
  });
});
