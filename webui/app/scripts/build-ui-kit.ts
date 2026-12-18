/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Writes the UI kit's builds (specs/Design-System/UI-Kit.md § The shared
 * foundation, § The Question Kit, § The Extension Page Kit) from
 * assets/ui-kit/ah-ui-kit.css, assets/ui-kit/extension-kit.css,
 * assets/ui-kit/ah-chart.js, assets/feedback-kit/question-layer.css and
 * webui/app/src/app.css:
 *
 *   assets/ui-kit/built/ah-ui-kit.css         the document build
 *   assets/ui-kit/built/ah-ui-kit.scoped.css  the scoped build
 *   assets/ui-kit/built/extension-kit.css     the Extension Page Kit layer
 *                                             (from assets/ui-kit/extension-kit.css)
 *   assets/feedback-kit/feedback-kit.css      the document build + the question layer
 *   assets/feedback-kit/feedback-client.js    its chart module region (the rest is hand-written)
 *   assets/feedback-kit/feedback-portable-subset.json
 *                                             the portable subset's allowlist
 *                                             (webui/shared/src/lib/feedback-portable-subset.ts)
 *
 * Usage (from webui/app, or `just ui-kit-build` from the root):
 *   npx tsx scripts/build-ui-kit.ts           write the builds
 *   npx tsx scripts/build-ui-kit.ts --check   exit 1 if they are stale
 *
 * The builds are committed; webui/app/src/__tests__/ui-kit-foundation.test.ts
 * and question-kit.test.ts fail when they differ from a fresh build (the "no
 * drift" guard).
 */

import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

import { feedbackPortableSubsetJson } from '../../shared/src/lib/feedback-portable-subset';
import {
  buildDocument,
  buildExtensionScoped,
  buildFeedbackKit,
  buildScoped,
  inlineChartModule,
} from './ui-kit/build';

const here = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(here, '../../..');
export const UI_KIT_SOURCE = join(ROOT, 'assets/ui-kit/ah-ui-kit.css');
export const UI_KIT_BUILT = join(ROOT, 'assets/ui-kit/built');
export const EXTENSION_KIT_SOURCE = join(ROOT, 'assets/ui-kit/extension-kit.css');
const APP_CSS = join(ROOT, 'webui/app/src/app.css');
export const CHART_MODULE = join(ROOT, 'assets/ui-kit/ah-chart.js');
export const FEEDBACK_KIT_DIR = join(ROOT, 'assets/feedback-kit');
export const QUESTION_LAYER = join(FEEDBACK_KIT_DIR, 'question-layer.css');

/** The builds a fresh run would write, by file name. */
export function freshBuilds(): Record<string, string> {
  const source = readFileSync(UI_KIT_SOURCE, 'utf8');
  const appCss = readFileSync(APP_CSS, 'utf8');
  return {
    'ah-ui-kit.css': buildDocument(source, appCss),
    'ah-ui-kit.scoped.css': buildScoped(source),
    'extension-kit.css': buildExtensionScoped(readFileSync(EXTENSION_KIT_SOURCE, 'utf8')),
  };
}

/** The Question Kit's generated files (in assets/feedback-kit/), by file name. */
export function freshQuestionKit(): Record<string, string> {
  const source = readFileSync(UI_KIT_SOURCE, 'utf8');
  const appCss = readFileSync(APP_CSS, 'utf8');
  const layer = readFileSync(QUESTION_LAYER, 'utf8');
  const client = readFileSync(join(FEEDBACK_KIT_DIR, 'feedback-client.js'), 'utf8');
  return {
    'feedback-kit.css': buildFeedbackKit(source, appCss, layer),
    'feedback-client.js': inlineChartModule(client, readFileSync(CHART_MODULE, 'utf8')),
    'feedback-portable-subset.json': feedbackPortableSubsetJson(),
  };
}

function main(): void {
  const check = process.argv.includes('--check');
  const stale: string[] = [];
  const outputs: Array<[string, Record<string, string>]> = [
    [UI_KIT_BUILT, freshBuilds()],
    [FEEDBACK_KIT_DIR, freshQuestionKit()],
  ];
  for (const [dir, builds] of outputs) {
    for (const [name, text] of Object.entries(builds)) {
      const path = join(dir, name);
      const shown = relative(ROOT, path);
      const current = existsSync(path) ? readFileSync(path, 'utf8') : null;
      if (current === text) continue;
      if (check) {
        stale.push(shown);
      } else {
        mkdirSync(dir, { recursive: true });
        writeFileSync(path, text);
        console.log(`wrote ${shown}`);
      }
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
