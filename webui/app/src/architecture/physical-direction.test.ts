/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Right-to-left-ready layouts (specs/Localization.md § Right-to-left layouts,
 * § Source-code checks, L10N-AREQ1): a file that uses the localization runtime
 * lays out with Tailwind 4's logical utilities (`ms-`/`me-`, `ps-`/`pe-`,
 * `start-`/`end-`, `text-start`/`text-end`), never the physical ones, so it
 * mirrors under a right-to-left locale. The rule turns on per file as each
 * extraction task makes the file import the runtime, so no shared allowlist is
 * edited; L10N.T29 extends it to every file of the namespace map.
 *
 * @vitest-environment node
 */

import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, resolve } from 'node:path';

import { describe, expect, it } from 'vitest';

const APP_SRC = resolve(__dirname, '..');
const SHARED_SRC = resolve(__dirname, '../../../shared/src');

/** A physical-direction utility, with any variant prefixes (`md:`, `hover:`) and a `-` value. */
const PHYSICAL =
  /(?<=^|["'`\s:])-?(?:m[lr]|p[lr]|left|right|scroll-m[lr]|scroll-p[lr]|border-[lr]|rounded-[lr]|rounded-[tb][lr])-[a-z0-9[\]./%-]+(?=$|["'`\s])|(?<=^|["'`\s:])(?:text-left|text-right|float-left|float-right|clear-left|clear-right)(?=$|["'`\s])/g;

/** Whether a source uses the localization runtime. */
export function usesL10nRuntime(source: string): boolean {
  return /from\s+['"](?:@agent-harbor\/webui-shared\/l10n|(?:\.\.?\/)+(?:[\w-]+\/)*l10n)['"]/.test(
    source,
  );
}

/** The physical-direction utilities a source names. */
export function physicalDirectionClasses(source: string): string[] {
  return [...source.matchAll(PHYSICAL)].map(m => m[0]);
}

function sourceFiles(dir: string): string[] {
  const files: string[] = [];
  for (const name of readdirSync(dir)) {
    if (
      name === 'node_modules' ||
      name === '__tests__' ||
      name === '__fixtures__' ||
      name === 'stories'
    )
      continue;
    const path = join(dir, name);
    if (statSync(path).isDirectory()) files.push(...sourceFiles(path));
    else if (/\.(?:ts|tsx)$/.test(name) && !/\.(?:test|stories)\.tsx?$/.test(name))
      files.push(path);
  }
  return files;
}

describe('physical-direction utilities', () => {
  it('l10n_direction_classes', () => {
    const imports = "import { format } from '@agent-harbor/webui-shared/l10n';\n";
    const physical = `${imports}<div class="ml-2 md:pr-4 text-left -left-1 rounded-l-md">`;
    expect(usesL10nRuntime(physical)).toBe(true);
    expect(physicalDirectionClasses(physical)).toEqual([
      'ml-2',
      'pr-4',
      'text-left',
      '-left-1',
      'rounded-l-md',
    ]);
    const logical = `${imports}<div class="ms-2 md:pe-4 text-start -start-1 rounded-s-md">`;
    expect(physicalDirectionClasses(logical)).toEqual([]);
    // A file that does not import the runtime is not checked yet.
    expect(usesL10nRuntime('<div class="ml-2">')).toBe(false);
    // Prose and CSS properties are not utilities.
    expect(
      physicalDirectionClasses(`${imports}const s = "margin-left: 2px; padding-right";`),
    ).toEqual([]);
  });

  it('files that use the localization runtime lay out with logical utilities', () => {
    const offenders: string[] = [];
    for (const file of [...sourceFiles(APP_SRC), ...sourceFiles(SHARED_SRC)]) {
      const source = readFileSync(file, 'utf8');
      if (!usesL10nRuntime(source)) continue;
      for (const cls of physicalDirectionClasses(source)) {
        offenders.push(`${relative(resolve(APP_SRC, '../../..'), file)}: ${cls}`);
      }
    }
    expect(offenders, 'use ms-/me-, ps-/pe-, start-/end-, text-start/text-end').toEqual([]);
  });
});
