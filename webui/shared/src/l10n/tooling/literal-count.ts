// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The count behind `just l10n-literal-count` (scripts/l10n-literal-count.ts;
 * specs/Localization.md § Source-code checks): the literal-string rule run on
 * every file, whether or not it imports the runtime. Tests, stories and type
 * tests are not counted.
 */

import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { basename, dirname, join, relative, resolve } from 'node:path';

import * as tsParser from '@typescript-eslint/parser';
import { Linter } from 'eslint';

import {
  importsTheRuntime,
  l10nEslintPlugin,
  namespaceOfPath,
  repoRoot,
} from './eslint-literal-strings.mjs';

const NOT_COUNTED =
  /(\.test|\.spec|\.stories|\.type-test|\.d)\.[cm]?tsx?$|\/(__tests__|test|node_modules|dist)\//;

export type FileCount = {
  file: string;
  count: number;
  importsRuntime: boolean;
  findings: string[];
};

/** The counted source files under `path`, sorted. */
export function sources(path: string, out: string[]): void {
  const stat = statSync(path);
  if (stat.isDirectory()) {
    for (const entry of readdirSync(path).sort()) sources(join(path, entry), out);
  } else if (/\.[cm]?tsx?$/.test(path) && !NOT_COUNTED.test(path.split('\\').join('/'))) {
    out.push(path);
  }
}

/** The literals of one file, by the rule with `everyFile`. */
export function countFile(path: string): FileCount {
  const code = readFileSync(path, 'utf8');
  const linter = new Linter({ configType: 'flat', cwd: '/' });
  const messages = linter.verify(
    code,
    [
      {
        files: ['**/*.{ts,tsx,mts,cts}'],
        // Inline comments neither hide a literal (eslint-disable) nor add a
        // finding of their own (a directive for an unknown rule).
        linterOptions: { noInlineConfig: true, reportUnusedDisableDirectives: 'off' },
        languageOptions: {
          parser: tsParser,
          parserOptions: { ecmaFeatures: { jsx: path.endsWith('x') }, sourceType: 'module' },
        },
        plugins: { 'ah-l10n': l10nEslintPlugin },
        rules: { 'ah-l10n/literal-strings': ['error', { everyFile: true }] },
      },
    ],
    path,
  );
  const fatal = messages.find(m => m.fatal);
  if (fatal) throw new Error(`${path}: ${fatal.message}`);
  const found = messages.filter(m => m.ruleId === RULE_ID);
  return {
    file: relative(repoRoot, path),
    count: found.length,
    importsRuntime: [...code.matchAll(/from\s+['"]([^'"]+)['"]/g)].some(([, source]) =>
      importsTheRuntime(source ?? '', path),
    ),
    findings: found.map(m => `${m.line}:${m.column} ${m.message}`),
  };
}

const RULE_ID = 'ah-l10n/literal-strings';

type NamespaceMap = Parameters<typeof namespaceOfPath>[0];

/**
 * The counted files of one namespace of `webui/l10n/namespaces.json`: every
 * file under its prefixes (a prefix `routes/portal` also covers
 * `routes/portal.tsx`), or under the default root for the default namespace,
 * that the map's own lookup assigns to it. An extraction task's acceptance is
 * `--max 0 --namespace <its namespace>`, so its area is the map's, not a list
 * written again by hand.
 */
export function namespaceSources(namespace: string, root = repoRoot): string[] | undefined {
  const map = JSON.parse(
    readFileSync(join(root, 'webui/l10n/namespaces.json'), 'utf8'),
  ) as NamespaceMap;
  const prefixes =
    namespace === map.default.namespace ? [map.default.root] : map.namespaces[namespace];
  if (prefixes === undefined) return undefined;
  const found = new Set<string>();
  for (const prefix of prefixes) {
    const path = join(root, prefix);
    const candidates: string[] = [];
    if (existsSync(path) && statSync(path).isDirectory()) sources(path, candidates);
    // Files named after the prefix: routes/portal.tsx for routes/portal.
    if (existsSync(dirname(path))) {
      for (const entry of readdirSync(dirname(path))) {
        const file = join(dirname(path), entry);
        if (entry.startsWith(`${basename(path)}.`) && statSync(file).isFile())
          sources(file, candidates);
      }
    }
    for (const file of candidates)
      if (namespaceOfPath(map, relative(root, file)) === namespace) found.add(file);
  }
  return [...found].sort();
}

/**
 * `just l10n-literal-count [--max N] [--json] <path>...`, writing to `out`;
 * returns the exit code: 0, 1 when the total is above `--max`, 2 on a usage
 * error. Paths are relative to the repository root.
 */
export function runCli(argv: readonly string[], out: { write(text: string): unknown }): number {
  let max: number | undefined;
  let json = false;
  const paths: string[] = [];
  const namespaces: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--max') max = Number(argv[++i]);
    else if (argv[i] === '--json') json = true;
    else if (argv[i] === '--namespace') namespaces.push(argv[++i] ?? '');
    else paths.push(resolve(repoRoot, argv[i]));
  }
  if (
    paths.length + namespaces.length === 0 ||
    (max !== undefined && !(Number.isInteger(max) && max >= 0))
  ) {
    out.write('usage: just l10n-literal-count [--max N] [--json] (--namespace <ns> | <path>)...\n');
    return 2;
  }
  const files: string[] = [];
  for (const namespace of namespaces) {
    const found = namespaceSources(namespace);
    if (found === undefined) {
      out.write(`l10n-literal-count: no namespace ${namespace} in webui/l10n/namespaces.json\n`);
      return 2;
    }
    files.push(...found);
  }
  for (const path of paths) {
    if (!existsSync(path)) {
      out.write(`l10n-literal-count: no such path: ${relative(repoRoot, path)}\n`);
      return 2;
    }
    sources(path, files);
  }
  const counts = files.map(countFile).filter(c => c.count > 0);
  const total = counts.reduce((sum, c) => sum + c.count, 0);
  if (json) {
    out.write(`${JSON.stringify({ total, scanned: files.length, files: counts }, null, 2)}\n`);
  } else {
    for (const c of counts) {
      const note = c.importsRuntime ? '' : '  (does not import the runtime)';
      out.write(`${String(c.count).padStart(5)}  ${c.file}${note}\n`);
    }
    out.write(
      `${String(total).padStart(5)}  total in ${counts.length} files with literals, ${files.length} scanned\n`,
    );
  }
  return max !== undefined && total > max ? 1 : 0;
}
