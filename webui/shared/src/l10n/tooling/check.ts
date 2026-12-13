// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The catalog checker over PO trees of MessageFormat 2 messages
 * (specs/Localization.md § Catalog checker; `just l10n-check`). It fails when:
 *
 * 1. a file does not parse, a message is not MessageFormat 2, or a typed ID does
 *    not start with its namespace;
 * 2. a locale has a message English does not, or uses a variable the English
 *    message does not declare;
 * 3. a locale lacks a message English has, or leaves it untranslated, fuzzy, or
 *    equal to the English text although that text is not only glossary terms and
 *    placeholders (an entry commented `l10n: same-as-source` is exempt);
 * 4. a first-wave locale whose directory exists lacks a namespace file English has;
 * 5. a glossary term of an English message is missing from its translation;
 * 6. two literals of a namespace share a catalog ID with different texts.
 *
 * The Fluent trees of the Rust crates are checked by `ah-l10n-check`.
 */

import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

import { MessageFormat } from 'messageformat';

import { catalogId, parsePo, type PoEntry } from './po';

export type Rule = 1 | 2 | 3 | 4 | 5 | 6;

export type Finding = { rule: Rule; file: string; message: string };

export type CheckOptions = {
  /** The tree, e.g. `webui/l10n` (holding `<locale>/<namespace>.po`). */
  tree: string;
  /** First-wave locales (rule 4 applies to these when their directory exists). */
  firstWave: readonly string[];
  /** Terms never translated (l10n/glossary.toml). */
  glossary: readonly string[];
  /** Rules to run (all by default); a test disables one to prove its fixture. */
  rules?: ReadonlySet<Rule>;
};

const PSEUDO = new Set(['en-XA', 'ar-XB']);

/** The variables a MessageFormat 2 message uses or declares; throws on bad syntax. */
export function variablesOf(source: string): Set<string> {
  new MessageFormat('en', source); // validates the syntax
  const names = new Set<string>();
  for (const match of source.matchAll(/\$([A-Za-z_][\w-]*)/g)) names.add(match[1]);
  return names;
}

function isOnlyGlossaryAndPlaceholders(text: string, glossary: readonly string[]): boolean {
  let rest = text.replace(/\{\$[^}]*\}/g, '');
  for (const term of [...glossary].sort((a, b) => b.length - a.length))
    rest = rest.split(term).join('');
  rest = rest.replace(/`[^`]*`/g, '');
  return !/\p{L}/u.test(rest);
}

function glossaryTerms(text: string, glossary: readonly string[]): string[] {
  const terms = glossary.filter(term =>
    new RegExp(
      `(^|[^\\p{L}\\p{N}])${term.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}($|[^\\p{L}\\p{N}])`,
      'u',
    ).test(text),
  );
  for (const code of text.matchAll(/`[^`]+`/g)) terms.push(code[0]);
  return terms;
}

/** Runs the checker; returns every finding (empty when the tree is clean). */
export function checkPoTree(options: CheckOptions): Finding[] {
  const rules = options.rules ?? new Set<Rule>([1, 2, 3, 4, 5, 6]);
  const findings: Finding[] = [];
  const report = (rule: Rule, file: string, message: string) => {
    if (rules.has(rule)) findings.push({ rule, file, message });
  };
  const locales = existsSync(options.tree)
    ? readdirSync(options.tree, { withFileTypes: true })
        .filter(d => d.isDirectory() && d.name !== 'templates' && !PSEUDO.has(d.name))
        .map(d => d.name)
    : [];
  const read = (locale: string, file: string): PoEntry[] | undefined => {
    const path = join(options.tree, locale, file);
    try {
      return parsePo(readFileSync(path, 'utf8'), path).filter(
        e => !(e.id === '' && e.ctx === undefined),
      );
    } catch (error) {
      report(1, path, (error as Error).message);
      return undefined;
    }
  };

  // English is two files per namespace: the typed IDs of en/<namespace>.po
  // and the literals extraction writes to templates/<namespace>.pot
  // (fleet-review-2, part 4e M3: with en/*.po alone, every literal a locale
  // translates was "a message English does not have").
  const listed = (dir: string, extension: string) =>
    existsSync(join(options.tree, dir))
      ? readdirSync(join(options.tree, dir))
          .filter(f => f.endsWith(extension))
          .map(f => f.slice(0, -extension.length))
      : [];
  const englishNamespaces = [
    ...new Set([...listed('en', '.po'), ...listed('templates', '.pot')]),
  ].sort();
  const englishFiles = englishNamespaces.map(namespace => `${namespace}.po`);
  const english = new Map<string, Map<string, { entry: PoEntry; vars: Set<string> }>>();
  for (const namespace of englishNamespaces) {
    const file = `${namespace}.po`;
    const path = join(options.tree, 'en', file);
    const messages = new Map<string, { entry: PoEntry; vars: Set<string> }>();
    const texts = new Map<string, string>();
    const typedIds = existsSync(path) ? (read('en', file) ?? []) : [];
    const template = existsSync(join(options.tree, 'templates', `${namespace}.pot`))
      ? (read('templates', `${namespace}.pot`) ?? [])
      : [];
    // The template repeats en's typed IDs, so those are taken from en, their
    // source; a literal with an explicit id (also an `id:` context) exists only
    // in the template and stays (fleet-review-2, review-l10n-ah-extract-fixes).
    const enIds = new Set(typedIds.map(catalogId));
    const templatePath = join(options.tree, 'templates', `${namespace}.pot`);
    const sources = [
      ...typedIds.map(entry => ({ entry, path })),
      ...template
        .filter(entry => !enIds.has(catalogId(entry)))
        .map(entry => ({ entry, path: templatePath })),
    ];
    // Each finding names the file the message comes from.
    for (const { entry, path } of sources) {
      if (entry.ctx?.startsWith('id:') && !entry.ctx.slice(3).startsWith(`${namespace}-`)) {
        report(1, path, `typed ID ${entry.ctx.slice(3)} does not start with ${namespace}-`);
      }
      let vars = new Set<string>();
      try {
        vars = variablesOf(entry.id);
      } catch (error) {
        report(1, path, `${catalogId(entry)} is not MessageFormat 2: ${(error as Error).message}`);
      }
      const id = catalogId(entry);
      const identity = `${entry.ctx ?? ''}\u0000${entry.id}`;
      const previous = texts.get(id);
      if (previous !== undefined && previous !== identity) {
        report(6, path, `two literals share ${id} with different texts`);
      }
      texts.set(id, identity);
      messages.set(id, { entry, vars });
    }
    english.set(namespace, messages);
  }

  for (const locale of locales.filter(l => l !== 'en')) {
    if (options.firstWave.includes(locale)) {
      for (const file of englishFiles) {
        if (!existsSync(join(options.tree, locale, file))) {
          report(4, join(options.tree, locale), `lacks ${file}, which English has`);
        }
      }
    }
    for (const file of readdirSync(join(options.tree, locale)).filter(f => f.endsWith('.po'))) {
      const namespace = file.slice(0, -3);
      const path = join(options.tree, locale, file);
      const source = english.get(namespace);
      const entries = read(locale, file);
      if (entries === undefined) continue;
      if (source === undefined) {
        report(2, path, `no English catalog has namespace ${namespace}`);
        continue;
      }
      const seen = new Set<string>();
      for (const entry of entries) {
        const id = catalogId(entry);
        seen.add(id);
        const en = source.get(id);
        if (en === undefined) {
          report(2, path, `${id} is not in the English catalog`);
          continue;
        }
        const sameAsSource = entry.comments.some(c => c.includes('l10n: same-as-source'));
        if (entry.str === '' || entry.flags.includes('fuzzy')) {
          report(3, path, `${id} is ${entry.str === '' ? 'untranslated' : 'fuzzy'}`);
          continue;
        }
        let vars: Set<string>;
        try {
          vars = variablesOf(entry.str);
        } catch (error) {
          report(
            1,
            path,
            `${id}: the translation is not MessageFormat 2: ${(error as Error).message}`,
          );
          continue;
        }
        for (const v of vars) {
          if (!en.vars.has(v))
            report(2, path, `${id} uses $${v}, which the English message does not declare`);
        }
        if (
          !sameAsSource &&
          entry.str === en.entry.id &&
          !isOnlyGlossaryAndPlaceholders(en.entry.id, options.glossary)
        ) {
          report(3, path, `${id} is the English text (mark it "l10n: same-as-source" if intended)`);
        }
        for (const term of glossaryTerms(en.entry.id, options.glossary)) {
          if (!entry.str.includes(term)) report(5, path, `${id} drops the glossary term ${term}`);
        }
      }
      for (const id of source.keys()) {
        if (!seen.has(id)) report(3, path, `${id} is missing`);
      }
    }
  }
  return findings;
}
