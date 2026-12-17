/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Writes the UI kit's two builds (specs/Design-System/UI-Kit.md § The shared
 * foundation) from assets/ui-kit/ah-ui-kit.css and webui/app/src/app.css:
 *
 *   assets/ui-kit/built/ah-ui-kit.css         the document build
 *   assets/ui-kit/built/ah-ui-kit.scoped.css  the scoped build
 *
 * Usage (from webui/app, or `just ui-kit-build` from the root):
 *   npx tsx scripts/build-ui-kit.ts           write the builds
 *   npx tsx scripts/build-ui-kit.ts --check   exit 1 if they are stale
 *
 * The builds are committed; webui/app/src/__tests__/ui-kit-foundation.test.ts
 * fails when they differ from a fresh build (the "no drift" guard).
 */

import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { buildDocument, buildScoped } from './ui-kit/build';

const here = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(here, '../../..');
export const UI_KIT_SOURCE = join(ROOT, 'assets/ui-kit/ah-ui-kit.css');
export const UI_KIT_BUILT = join(ROOT, 'assets/ui-kit/built');
const APP_CSS = join(ROOT, 'webui/app/src/app.css');

/** The builds a fresh run would write, by file name. */
export function freshBuilds(): Record<string, string> {
  const source = readFileSync(UI_KIT_SOURCE, 'utf8');
  const appCss = readFileSync(APP_CSS, 'utf8');
  return {
    'ah-ui-kit.css': buildDocument(source, appCss),
    'ah-ui-kit.scoped.css': buildScoped(source),
  };
}

function main(): void {
  const check = process.argv.includes('--check');
  const builds = freshBuilds();
  const stale: string[] = [];
  for (const [name, text] of Object.entries(builds)) {
    const path = join(UI_KIT_BUILT, name);
    const current = existsSync(path) ? readFileSync(path, 'utf8') : null;
    if (current === text) continue;
    if (check) {
      stale.push(name);
    } else {
      mkdirSync(UI_KIT_BUILT, { recursive: true });
      writeFileSync(path, text);
      console.log(`wrote assets/ui-kit/built/${name}`);
    }
  }
  if (stale.length > 0) {
    console.error(
      `stale UI kit builds: ${stale.join(', ')} (run \`just ui-kit-build\` and commit them)`,
    );
    process.exit(1);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) main();
