// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The TypeScript leg of `just l10n-extract` (specs/Localization.md § Message
 * API, "Extraction"; § Message format and message IDs):
 *
 * - writes each namespace's template `webui/l10n/templates/<namespace>.pot`:
 *   every `` t`…` `` and `tn(…)` literal its files hold (found by the same
 *   transform the build runs, so the catalog IDs agree), and the English typed
 *   IDs of `webui/l10n/en/<namespace>.po`;
 * - merges every translated locale's `webui/l10n/<locale>/<namespace>.po`
 *   against it as gettext's msgmerge does: a message keeps its translation; a
 *   reworded literal at the same source file carries its old translation as
 *   `#, fuzzy` with the previous `#| msgid`; a translation whose message is
 *   gone stays as an obsolete `#~` entry;
 * - writes `webui/shared/src/l10n/msg.generated.d.ts`, the types of the
 *   `virtual:ah-l10n/msg` typed IDs the Vite plugin generates, so tsc accepts
 *   `msg.<namespace>.<name>(args)` with each message's own arguments.
 *
 * With `check`, nothing is written and every stale file is reported.
 */

import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, relative } from 'node:path';

import { variablesOf } from './check';
import { repoRoot } from './eslint-literal-strings.mjs';
import { namespaceSources } from './literal-count';
import { catalogId, obsoleteEntry, parsePo, type PoEntry, writePo } from './po';
import { KeyRegistry, type Literal, transformSource } from './transform';

type NamespaceMap = {
  namespaces: Record<string, string[]>;
  default: { namespace: string; root: string };
};

/** Where the generated typed-ID declarations live, relative to the root. */
export const MSG_TYPES_PATH = 'webui/shared/src/l10n/msg.generated.d.ts';

function readMap(root: string): NamespaceMap {
  return JSON.parse(readFileSync(join(root, 'webui/l10n/namespaces.json'), 'utf8')) as NamespaceMap;
}

/** Every namespace of the map, the default one last. */
export function allNamespaces(root = repoRoot): string[] {
  const map = readMap(root);
  return [...Object.keys(map.namespaces), map.default.namespace];
}

function readPo(path: string): PoEntry[] {
  return existsSync(path) ? parsePo(readFileSync(path, 'utf8'), path) : [];
}

// The header has an empty msgid and no context; an obsolete `#~` block parses
// the same way, so it is told apart by its lines.
const isHeader = (entry: PoEntry) =>
  entry.id === '' && entry.ctx === undefined && entry.obsolete === undefined;

/** `webui/app/src/a.tsx:12:5` → `webui/app/src/a.tsx:12`, a PO source reference. */
const reference = (location: string) => location.replace(/:\d+$/, '');

/** The template entry of one literal (spec § Message format and message IDs). */
function literalEntry(literal: Literal): PoEntry {
  return {
    ctx: literal.explicitId !== undefined ? `id:${literal.explicitId}` : literal.ctx,
    // A plural's msgid is its whole MessageFormat 2 source, from which its key is
    // read back (po.ts pluralParts); any other literal's is its hashed text.
    id: literal.plural !== undefined ? literal.source : literal.text,
    str: '',
    flags: [],
    comments: literal.comment !== undefined ? [literal.comment] : [],
    references: [reference(literal.location)],
  };
}

/** A namespace's template entries, sorted by catalog ID. */
export function templateEntries(namespace: string, root = repoRoot): PoEntry[] {
  const registry = new KeyRegistry();
  const byId = new Map<string, PoEntry>();
  for (const file of namespaceSources(namespace, root) ?? []) {
    const code = readFileSync(file, 'utf8');
    if (!/\bt`|\bt\(|\btn\(/.test(code)) continue;
    const { literals } = transformSource(code, relative(root, file), namespace, registry);
    for (const literal of literals) {
      const existing = byId.get(literal.id);
      if (existing === undefined) {
        byId.set(literal.id, literalEntry(literal));
        continue;
      }
      // The same message at another call site: its location, and its
      // translator comment if it adds one, join the entry.
      if (!existing.references.includes(reference(literal.location)))
        existing.references.push(reference(literal.location));
      if (literal.comment !== undefined && !existing.comments.includes(literal.comment))
        existing.comments.push(literal.comment);
    }
  }
  // The English typed IDs: their source is the en catalog itself.
  for (const entry of readPo(join(root, 'webui/l10n/en', `${namespace}.po`))) {
    if (!entry.ctx?.startsWith('id:') || entry.obsolete) continue;
    byId.set(catalogId(entry), {
      ctx: entry.ctx,
      id: entry.id,
      str: '',
      flags: [],
      comments: [...entry.comments],
      references: [...entry.references],
    });
  }
  return [...byId.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)).map(([, e]) => e);
}

const fileOf = (ref: string) => ref.replace(/:\d+$/, '');

/** A locale's catalog merged against the template, as msgmerge does. */
export function mergeCatalog(
  template: readonly PoEntry[],
  existing: readonly PoEntry[],
): PoEntry[] {
  const templateIds = new Set(template.map(catalogId));
  const old = new Map<string, PoEntry>();
  const kept: PoEntry[] = [];
  for (const entry of existing) {
    if (isHeader(entry)) continue;
    if (entry.obsolete) kept.push(entry);
    else old.set(catalogId(entry), entry);
  }
  const used = new Set<string>();
  const merged = template.map(entry => {
    const id = catalogId(entry);
    const previous = old.get(id);
    if (previous !== undefined) {
      used.add(id);
      // A typed ID (or an explicit-id literal) keeps its ID when its English
      // changes, so a translation of the old English is unconfirmed until a
      // translator checks it (spec § Message format and message IDs; part 4e
      // review M2). A text-keyed literal cannot get here with new text.
      const reworded = previous.id !== entry.id && previous.str !== '';
      if (!reworded) {
        return {
          ...entry,
          str: previous.str,
          flags: [...previous.flags],
          previous: previous.previous,
        };
      }
      // The English the translation was made for: an entry already fuzzy keeps
      // its first `#| msgid` through further rewordings, and English changed
      // back to it confirms the translation again.
      const original =
        previous.flags.includes('fuzzy') && previous.previous !== undefined
          ? previous.previous
          : previous.id;
      if (original === entry.id) {
        return { ...entry, str: previous.str, flags: previous.flags.filter(f => f !== 'fuzzy') };
      }
      return {
        ...entry,
        str: previous.str,
        flags: [...new Set([...previous.flags, 'fuzzy'])],
        previous: original,
      };
    }
    // A reworded literal: a translated message gone from the template whose
    // source file is one of this message's carries its translation, unconfirmed.
    const files = entry.references.map(fileOf);
    for (const [oldId, candidate] of old) {
      if (used.has(oldId) || templateIds.has(oldId) || candidate.str === '') continue;
      if (!candidate.references.some(ref => files.includes(fileOf(ref)))) continue;
      used.add(oldId);
      return { ...entry, str: candidate.str, flags: ['fuzzy'], previous: candidate.id };
    }
    return { ...entry };
  });
  for (const [id, entry] of old) {
    if (!used.has(id) && !templateIds.has(id) && entry.str !== '') kept.push(obsoleteEntry(entry));
  }
  return [...merged, ...kept];
}

/** `task-details` → `taskDetails`, as the Vite plugin names typed-ID groups. */
const camel = (kebab: string) =>
  kebab.replace(/[-.]([a-z0-9])/g, (_, c: string) => c.toUpperCase());

/**
 * The licence block the pre-commit SPDX hook would add, written by the
 * generator itself so the committed file is exactly what --check regenerates
 * (l10n-web-gb's finding). The hook leaves a file with this block unchanged.
 */
const GENERATED_HEADER =
  '/**\n * Copyright 2026 Schelling Point Labs Inc\n * SPDX-License-Identifier: AGPL-3.0-only\n */\n\n';

/** The declarations of `virtual:ah-l10n/msg` for the en typed IDs. */
export function msgTypes(root = repoRoot): string {
  const lines = [
    '// GENERATED by `just l10n-extract` from webui/l10n/en/*.po; do not edit.',
    '// The types of the typed IDs the l10n Vite plugin serves as virtual:ah-l10n/msg',
    '// (specs/Localization.md § Message API).',
    '',
    "declare module 'virtual:ah-l10n/msg' {",
    "  import type { Msg } from '@agent-harbor/webui-shared/l10n';",
    '',
    '  export const msg: {',
  ];
  for (const namespace of allNamespaces(root)) {
    const typed = readPo(join(root, 'webui/l10n/en', `${namespace}.po`)).filter(
      e => e.ctx?.startsWith('id:') && !e.obsolete,
    );
    if (typed.length === 0) continue;
    lines.push(`    readonly ${JSON.stringify(camel(namespace))}: {`);
    for (const entry of typed) {
      const id = entry.ctx!.slice(3);
      const name = camel(id.startsWith(`${namespace}-`) ? id.slice(namespace.length + 1) : id);
      const variables = [...variablesOf(entry.id)].sort();
      const args = variables.length
        ? `args: { ${variables.map(v => `readonly ${JSON.stringify(v)}: unknown`).join('; ')} }`
        : 'args?: Record<string, never>';
      lines.push(`      readonly ${JSON.stringify(name)}: (${args}) => Msg;`);
    }
    lines.push('    };');
  }
  lines.push('  };', '}', '');
  if (!lines.some(line => line.startsWith('    readonly '))) {
    // No typed IDs yet: an empty table, and no import left unused.
    return (
      GENERATED_HEADER +
      [...lines.slice(0, 5), '  export const msg: Record<string, never>;', '}', ''].join('\n')
    );
  }
  return GENERATED_HEADER + lines.join('\n');
}

/** The translated locales: every catalog directory but `en` and `templates`. */
function translatedLocales(root: string): string[] {
  const tree = join(root, 'webui/l10n');
  return readdirSync(tree, { withFileTypes: true })
    .filter(d => d.isDirectory() && d.name !== 'en' && d.name !== 'templates')
    .map(d => d.name)
    .sort();
}

/**
 * Runs the extraction. Returns the files it wrote, or with `check` the files
 * that are stale (repository-relative).
 */
export function extractWebui(options: { root?: string; check?: boolean } = {}): string[] {
  const root = options.root ?? repoRoot;
  const outputs = new Map<string, string>();
  for (const namespace of allNamespaces(root)) {
    const template = templateEntries(namespace, root);
    outputs.set(`webui/l10n/templates/${namespace}.pot`, writePo('', template));
    for (const locale of translatedLocales(root)) {
      const path = `webui/l10n/${locale}/${namespace}.po`;
      const existing = readPo(join(root, path));
      outputs.set(path, writePo(locale, mergeCatalog(template, existing)));
    }
  }
  outputs.set(MSG_TYPES_PATH, msgTypes(root));
  const changed: string[] = [];
  for (const [path, text] of outputs) {
    const absolute = join(root, path);
    const current = existsSync(absolute) ? readFileSync(absolute, 'utf8') : undefined;
    if (current === text) continue;
    changed.push(path);
    if (!options.check) {
      mkdirSync(dirname(absolute), { recursive: true });
      writeFileSync(absolute, text);
    }
  }
  return changed;
}
