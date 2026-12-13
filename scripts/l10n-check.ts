// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * `just l10n-check` (specs/Localization.md § Catalog checker): runs the PO
 * checker over `webui/l10n` with the first-wave locales of `l10n/locales.toml`
 * and the terms of `l10n/glossary.toml`. Exit status 1 when any rule fails.
 * The Rust crates' Fluent catalogs are checked when they build (`ah-l10n`'s
 * build helper) and their literal files by `ah-l10n-extract --check`, which
 * the recipe runs too.
 */

import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

import { checkPoTree } from '../webui/shared/src/l10n/tooling/check';

// `just` runs recipes from the repository root (tsx may run this file as
// CommonJS, where import.meta.dirname is undefined).
const ROOT = process.cwd();
if (!existsSync(join(ROOT, 'l10n', 'locales.toml'))) {
  process.stderr.write('l10n-check: run from the repository root (just l10n-check)\n');
  process.exit(2);
}

/** The quoted strings of a TOML array value named `key` (the shapes these files use). */
function tomlStrings(file: string, key: string): string[] {
  const text = readFileSync(join(ROOT, file), 'utf8');
  const match = new RegExp(`^${key}\\s*=\\s*\\[([\\s\\S]*?)\\]`, 'm').exec(text);
  if (!match) throw new Error(`${file}: no ${key} array`);
  return [...match[1].matchAll(/"((?:[^"\\]|\\.)*)"/g)].map(m => JSON.parse(`"${m[1]}"`) as string);
}

const firstWave = tomlStrings('l10n/locales.toml', 'first-wave');
const glossary = ['products', 'tools', 'protocols'].flatMap(key =>
  tomlStrings('l10n/glossary.toml', key),
);

const findings = checkPoTree({ tree: join(ROOT, 'webui', 'l10n'), firstWave, glossary });
for (const finding of findings) {
  process.stderr.write(`rule ${finding.rule}: ${finding.file}: ${finding.message}\n`);
}
if (findings.length > 0) {
  process.stderr.write(`l10n-check: ${findings.length} finding(s)\n`);
  process.exit(1);
}
process.stdout.write('l10n-check: the WebUI catalogs pass\n');
