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
});
