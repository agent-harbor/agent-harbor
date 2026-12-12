// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The count behind `just l10n-literal-count` (scripts/l10n-literal-count.ts;
 * specs/Localization.md § Source-code checks): the literal-string rule run on
 * every file, whether or not it imports the runtime. Tests, stories and type
 * tests are not counted.
 */

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative } from 'node:path';

import * as tsParser from '@typescript-eslint/parser';
import { Linter } from 'eslint';

import { l10nEslintPlugin, repoRoot } from './eslint-literal-strings.mjs';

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
  const fatal = messages.find(m => m.fatal || m.ruleId === null);
  if (fatal) throw new Error(`${path}: ${fatal.message}`);
  return {
    file: relative(repoRoot, path),
    count: messages.length,
    importsRuntime: /from ['"](@agent-harbor\/webui-shared\/l10n|virtual:ah-l10n\/msg)['"]/.test(
      code,
    ),
    findings: messages.map(m => `${m.line}:${m.column} ${m.message}`),
  };
}
