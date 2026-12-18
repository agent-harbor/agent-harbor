// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Gettext PO catalogs holding MessageFormat 2 messages (specs/Localization.md
 * § Message format and message IDs, L10N-AREQ4):
 *
 * - a source-text message: `msgctxt` is its context (absent when it has none),
 *   `msgid` its source text; its catalog ID is the `t-` spelling of its key;
 * - a typed ID: `msgctxt` is `id:` and the ID, `msgid` its English source;
 * - `msgstr` is the translation, itself a MessageFormat 2 pattern; plurals and
 *   selects live inside the pattern (`.match`), never in `msgid_plural`;
 * - an unconfirmed translation carries `#, fuzzy` and is never shown.
 *
 * Build-time only (the Vite plugin, the extractor and the checker).
 */

import { idKey, literalKey, pluralKey, spell } from './keys';

/** One PO entry. */
export type PoEntry = {
  ctx?: string;
  id: string;
  str: string;
  flags: string[];
  /** Translator (`#.`) and reference (`#:`) comments, and the previous msgid (`#|`). */
  comments: string[];
  references: string[];
  previous?: string;
  /** An obsolete entry's `#~` lines, kept as they are so a rewrite keeps them. */
  obsolete?: string[];
};

function unquote(line: string, where: string): string {
  const match = /^"((?:[^"\\]|\\.)*)"$/.exec(line.trim());
  if (!match) throw new Error(`${where}: expected a quoted string, got ${line.trim()}`);
  return (match[1] ?? '').replace(/\\(.)/g, (_: string, c: string) => {
    const escapes: Record<string, string> = { n: '\n', t: '\t', r: '\r', '"': '"', '\\': '\\' };
    const escaped = escapes[c];
    if (escaped === undefined) throw new Error(`${where}: unknown escape \\${c}`);
    return escaped;
  });
}

/** Parses a PO file; the header entry (empty msgid) is returned with the rest. */
export function parsePo(text: string, name = 'catalog'): PoEntry[] {
  const entries: PoEntry[] = [];
  let entry: PoEntry = { id: '', str: '', flags: [], comments: [], references: [] };
  let field: 'ctx' | 'id' | 'str' | 'previous' | undefined;
  let started = false;
  let seen = new Set<string>();
  const flush = () => {
    if (started) entries.push(entry);
    entry = { id: '', str: '', flags: [], comments: [], references: [] };
    field = undefined;
    started = false;
    seen = new Set<string>();
  };
  text.split(/\r?\n/).forEach((raw, index) => {
    const where = `${name}:${index + 1}`;
    const line = raw.trimEnd();
    if (line.trim() === '') {
      flush();
      return;
    }
    // A comment, flag or obsolete line after a msgstr starts the next entry,
    // blank line or not, so a `#, fuzzy` never attaches to the entry above.
    if (line.startsWith('#') && field === 'str') flush();
    if (line.startsWith('#~')) {
      (entry.obsolete ??= []).push(line);
      started = true;
      return;
    }
    if (line.startsWith('#,')) {
      entry.flags.push(
        ...line
          .slice(2)
          .split(',')
          .map(f => f.trim())
          .filter(Boolean),
      );
      return;
    }
    if (line.startsWith('#:')) {
      entry.references.push(line.slice(2).trim());
      return;
    }
    if (line.startsWith('#| msgid ')) {
      entry.previous = unquote(line.slice(9), where);
      field = 'previous';
      return;
    }
    if (line.startsWith('#| "') && field === 'previous') {
      entry.previous = (entry.previous ?? '') + unquote(line.slice(3), where);
      return;
    }
    if (line.startsWith('#')) {
      entry.comments.push(line.replace(/^#\.?\s?/, ''));
      return;
    }
    const keyword = /^(msgctxt|msgid_plural|msgid|msgstr(?:\[\d+\])?)\s+(.*)$/.exec(line);
    if (keyword) {
      const [, name2 = '', rest = ''] = keyword;
      if (name2 === 'msgid_plural' || name2.startsWith('msgstr[')) {
        throw new Error(
          `${where}: ${name2}: plurals live inside the MessageFormat 2 pattern (.match), not in PO plural forms`,
        );
      }
      // A new msgctxt or msgid after a msgstr starts the next entry, blank line or not.
      if ((name2 === 'msgctxt' || name2 === 'msgid') && field === 'str') flush();
      started = true;
      field = name2 === 'msgctxt' ? 'ctx' : name2 === 'msgid' ? 'id' : 'str';
      if (seen.has(field)) throw new Error(`${where}: ${name2} given twice in one entry`);
      seen.add(field);
      const value = unquote(rest, where);
      if (field === 'ctx') entry.ctx = value;
      else entry[field] = value;
      return;
    }
    if (line.trim().startsWith('"') && field !== undefined) {
      const value = unquote(line, where);
      if (field === 'ctx') entry.ctx = (entry.ctx ?? '') + value;
      else entry[field] = (entry[field] ?? '') + value;
      return;
    }
    throw new Error(`${where}: not PO syntax: ${line}`);
  });
  flush();
  return entries;
}

/**
 * The `tn(…)` message the transform writes (transform.ts), read back: a
 * plural literal is keyed by its count name, singular and plural (spec
 * § Message API, Keys), not by its whole text, so its PO entry's `msgid` is
 * parsed to recover them.
 */
const PLURAL_SOURCE =
  /^\.local \$__n = \{\$([A-Za-z_][\w-]*) :number\}\n\.match \$__n\none \{\{([\s\S]*?)\}\}\n\* \{\{([\s\S]*)\}\}$/;

/** A plural literal's key inputs, or undefined for any other message. */
export function pluralParts(
  source: string,
): { count: string; singular: string; plural: string } | undefined {
  const match = PLURAL_SOURCE.exec(source);
  if (!match) return undefined;
  const [, count = '', singular = '', plural = ''] = match;
  return { count, singular, plural };
}

/** The key of an entry (spec § Message API, Keys). */
export function entryKey(entry: Pick<PoEntry, 'ctx' | 'id'>): bigint {
  if (entry.ctx?.startsWith('id:')) return idKey(entry.ctx.slice(3));
  const plural = pluralParts(entry.id);
  return plural
    ? pluralKey(entry.ctx, plural.count, plural.singular, plural.plural)
    : literalKey(entry.ctx, entry.id);
}

/** The catalog ID of an entry: the typed ID after `id:`, else the literal's `t-` spelling. */
export function catalogId(entry: Pick<PoEntry, 'ctx' | 'id'>): string {
  if (entry.ctx?.startsWith('id:')) return entry.ctx.slice(3);
  return spell(entryKey(entry));
}

/**
 * A locale's compiled catalog: catalog ID → MessageFormat 2 source. Fuzzy and
 * untranslated entries are left out, so the English text shows instead.
 */
export function compilePo(entries: readonly PoEntry[]): Record<string, string> {
  const out: Record<string, string> = {};
  for (const entry of entries) {
    if (entry.id === '' && entry.ctx === undefined) continue; // the header
    if (entry.flags.includes('fuzzy') || entry.str === '') continue;
    out[catalogId(entry)] = entry.str;
  }
  return out;
}

/**
 * An entry whose message is gone from the template, kept as PO's obsolete
 * `#~` lines so its translation is not lost (gettext's msgmerge does the same).
 */
export function obsoleteEntry(entry: PoEntry): PoEntry {
  const lines: string[] = [];
  const add = (keyword: string, value: string) =>
    quote(value)
      .split('\n')
      .forEach((line, i) => lines.push(i === 0 ? `#~ ${keyword} ${line}` : `#~ ${line}`));
  if (entry.ctx !== undefined) add('msgctxt', entry.ctx);
  add('msgid', entry.id);
  add('msgstr', entry.str);
  return { id: entry.id, str: entry.str, flags: [], comments: [], references: [], obsolete: lines };
}

function quote(value: string): string {
  const escaped = value
    .replace(/\\/g, '\\\\')
    .replace(/"/g, '\\"')
    .replace(/\t/g, '\\t')
    .replace(/\r/g, '\\r');
  const lines = escaped.split('\n');
  if (lines.length === 1) return `"${escaped}"`;
  return ['""', ...lines.map((l, i) => `"${l}${i < lines.length - 1 ? '\\n' : ''}"`)].join('\n');
}

/** The header every catalog starts with (spec § Message format and message IDs). */
export function poHeader(language: string): string {
  return [
    'msgid ""',
    'msgstr ""',
    `"Language: ${language}\\n"`,
    '"Content-Type: text/plain; charset=UTF-8\\n"',
    '"X-L10N-Format: messageformat-2\\n"',
  ].join('\n');
}

/** Writes entries as a PO file, header first. */
export function writePo(language: string, entries: readonly PoEntry[]): string {
  const blocks = [poHeader(language)];
  for (const entry of entries) {
    if (entry.obsolete) {
      blocks.push(entry.obsolete.join('\n'));
      continue;
    }
    if (entry.id === '' && entry.ctx === undefined) continue;
    const lines: string[] = [];
    for (const comment of entry.comments) lines.push(`#. ${comment}`);
    for (const reference of entry.references) lines.push(`#: ${reference}`);
    if (entry.flags.length) lines.push(`#, ${entry.flags.join(', ')}`);
    // Every line of a multi-line previous msgid carries the `#| ` marker.
    if (entry.previous !== undefined) {
      quote(entry.previous)
        .split('\n')
        .forEach((line, i) => lines.push(i === 0 ? `#| msgid ${line}` : `#| ${line}`));
    }
    if (entry.ctx !== undefined) lines.push(`msgctxt ${quote(entry.ctx)}`);
    lines.push(`msgid ${quote(entry.id)}`);
    lines.push(`msgstr ${quote(entry.str)}`);
    blocks.push(lines.join('\n'));
  }
  return `${blocks.join('\n\n')}\n`;
}
