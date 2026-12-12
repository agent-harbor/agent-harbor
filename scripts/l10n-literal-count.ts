// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * `just l10n-literal-count [--max N] [--json] <path>...`: the user-facing
 * literals left in an area (specs/Localization.md § Source-code checks).
 *
 * It runs the literal-string rule on every .ts/.tsx file under the paths,
 * whether or not the file imports the localization runtime, so it also counts
 * a file that renders text and has not been extracted yet, which the lint rule
 * alone does not see. An extraction task's acceptance test
 * (l10n_area_*_lint_clean in milestones/2026-12-10-Localization.milestones.org)
 * is `--max 0` over its area. Tests, stories and type tests are not counted.
 */

import { resolve } from 'node:path';

import { countFile, sources } from '../webui/shared/src/l10n/tooling/literal-count';
import { repoRoot } from '../webui/shared/src/l10n/tooling/eslint-literal-strings.mjs';

function main(argv: string[]): number {
  let max: number | undefined;
  let json = false;
  const paths: string[] = [];
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--max') max = Number(argv[++i]);
    else if (argv[i] === '--json') json = true;
    else paths.push(resolve(repoRoot, argv[i]));
  }
  if (paths.length === 0 || (max !== undefined && !Number.isInteger(max))) {
    process.stderr.write('usage: just l10n-literal-count [--max N] [--json] <path>...\n');
    return 2;
  }
  const files: string[] = [];
  for (const path of paths) sources(path, files);
  const counts = files.map(countFile).filter(c => c.count > 0);
  const total = counts.reduce((sum, c) => sum + c.count, 0);
  if (json) {
    process.stdout.write(`${JSON.stringify({ total, files: counts }, null, 2)}\n`);
  } else {
    for (const c of counts) {
      const note = c.importsRuntime ? '' : '  (does not import the runtime)';
      process.stdout.write(`${String(c.count).padStart(5)}  ${c.file}${note}\n`);
    }
    process.stdout.write(`${String(total).padStart(5)}  total in ${files.length} files\n`);
  }
  return max !== undefined && total > max ? 1 : 0;
}

if (process.argv[1] && resolve(process.argv[1]) === resolve(new URL(import.meta.url).pathname)) {
  process.exitCode = main(process.argv.slice(2));
}
