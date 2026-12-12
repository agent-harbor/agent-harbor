// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The WebUI runtime's keys, pseudo-locales and negotiation against the shared
 * vectors (specs/Localization.md § Message API, Keys; § Pseudo-locales,
 * L10N-AREQ5; § Tests). The vector files are written by the independent
 * reference `l10n/tools/l10n_vectors.py`, which `crates/ah-l10n` reads too.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

import { idKey, literalKey, pluralKey, spell } from './tooling/keys';
import { negotiate, requestedLocales } from './negotiate';
import { accent, FILLER, transformParts, type Part } from './pseudo';

const L10N_DIR = fileURLToPath(new URL('../../../../l10n/', import.meta.url));

type Table = Record<string, unknown>;

/**
 * Reads the generated vector files: `[name]` and `[[name]]` headers and
 * `key = value` lines whose values are JSON strings or inline tables of JSON
 * strings. That is the whole of what `l10n_vectors.py` writes.
 */
function readVectors(file: string): Record<string, Table | Table[]> {
  const doc: Record<string, Table | Table[]> = {};
  let current: Table = doc as Table;
  for (const raw of readFileSync(L10N_DIR + file, 'utf8').split('\n')) {
    const line = raw.trim();
    if (line === '' || line.startsWith('#')) continue;
    const array = /^\[\[([\w-]+)\]\]$/.exec(line);
    const table = /^\[([\w-]+)\]$/.exec(line);
    if (array) {
      const list = (doc[array[1]] ??= []) as Table[];
      current = {};
      list.push(current);
      continue;
    }
    if (table) {
      current = doc[table[1]] = {} as Table;
      continue;
    }
    const eq = line.indexOf(' = ');
    const key = line.slice(0, eq).trim();
    const value = line.slice(eq + 3).trim();
    if (value.startsWith('{')) {
      const inline: Table = {};
      for (const m of value.matchAll(/([\w-]+) = ("(?:[^"\\]|\\.)*")/g))
        inline[m[1]] = JSON.parse(m[2]);
      current[key] = inline;
    } else {
      current[key] = JSON.parse(value);
    }
  }
  return doc;
}

describe('l10n keys', () => {
  it('l10n_keys_cross_language', () => {
    const v = readVectors('key-vectors.toml');
    let compared = 0;
    const hex = (t: Table) => BigInt(`0x${t.key as string}`);
    const ctx = (t: Table) => (t.ctx as string) || undefined;
    for (const t of v.literal as Table[]) {
      const k = literalKey(ctx(t), t.text as string);
      expect(k, JSON.stringify(t)).toBe(hex(t));
      expect(spell(k)).toBe(t.spelling);
      compared++;
    }
    for (const t of v.id as Table[]) {
      const k = idKey(t.id as string);
      expect(k).toBe(hex(t));
      expect(spell(k)).toBe(t.spelling);
      compared++;
    }
    for (const t of v.plural as Table[]) {
      const k = pluralKey(ctx(t), t.count as string, t.singular as string, t.plural as string);
      expect(k, JSON.stringify(t)).toBe(hex(t));
      expect(spell(k)).toBe(t.spelling);
      compared++;
    }
    for (const t of v.spelling as Table[]) {
      expect(spell(hex(t))).toBe(t.spelling);
      compared++;
    }
    // Vacuity guard: every vector was compared, and the file is not trivially small.
    const total = ['literal', 'id', 'plural', 'spelling'].reduce(
      (n, name) => n + (v[name] as Table[]).length,
      0,
    );
    expect(compared).toBe(total);
    expect(total).toBeGreaterThanOrEqual(10);
  });
});

describe('l10n pseudo-locales', () => {
  it('l10n_pseudo_vectors_webui', () => {
    const v = readVectors('pseudo-vectors.toml');
    expect(v.filler).toBe(FILLER);
    const accents = v.accents as Table;
    expect(Object.keys(accents)).toHaveLength(52);
    for (const [plain, accented] of Object.entries(accents)) expect(accent(plain)).toBe(accented);
    const vectors = v.vector as Table[];
    expect(vectors.length).toBeGreaterThanOrEqual(5);
    for (const vector of vectors) {
      const source = vector.source as string;
      const args = vector.args as Record<string, string>;
      const parts: Part[] = [];
      let rest = source;
      for (let start = rest.indexOf('{$'); start >= 0; start = rest.indexOf('{$')) {
        if (start > 0) parts.push({ text: rest.slice(0, start) });
        const end = rest.indexOf('}', start);
        parts.push({ placeholder: args[rest.slice(start + 2, end)] });
        rest = rest.slice(end + 1);
      }
      if (rest !== '') parts.push({ text: rest });
      expect(transformParts('en-XA', parts), source).toBe(vector['en-XA']);
      expect(transformParts('ar-XB', parts), source).toBe(vector['ar-XB']);
    }
  });
});

describe('l10n negotiation', () => {
  const available = ['en', 'zh-Hans', 'ja', 'de', 'es', 'fr', 'pt-BR', 'bg'];
  const resolve = (preference: string | undefined, browser: string[]) =>
    negotiate(requestedLocales(preference, browser), available)[0];

  it('l10n_negotiation_table_webui', () => {
    const table: [string, string][] = [
      ['zh-TW', 'en'],
      ['zh-HK', 'en'],
      ['zh-CN', 'zh-Hans'],
      ['zh', 'zh-Hans'],
      ['pt-PT', 'pt-BR'],
      ['pt', 'pt-BR'],
      ['de-AT', 'de'],
      ['xx-YY', 'en'],
      ['bg-BG', 'bg'],
    ];
    for (const [tag, expected] of table) {
      expect(resolve(undefined, [tag]), `browser ${tag}`).toBe(expected);
      expect(resolve(tag, ['fr-FR']), `preference ${tag}`).toBe(expected);
    }
    // The account preference wins over the browser's languages.
    expect(resolve('de', ['fr-FR', 'ja'])).toBe('de');
    expect(resolve('auto', ['fr-FR', 'ja'])).toBe('fr');
    // The chain keeps the browser's order and ends in en.
    expect(negotiate(requestedLocales(undefined, ['de-AT', 'fr-CA']), available)).toEqual([
      'de',
      'fr',
      'en',
    ]);
  });

  it('l10n_negotiation_negative_control', () => {
    // No preference and an English browser: English.
    expect(resolve(undefined, ['en-US'])).toBe('en');
  });
});
