/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The built-site check: reads the static export `next build` writes to `out/`
 * and reports
 * - every internal link or asset (`href`/`src` starting with `/` or `#`) that
 *   names no exported file, or an anchor no element of its page carries, and
 * - every legacy term or unbacked claim (`scripts/site-checks.ts`) in the copy
 *   of an exported page.
 *
 * Usage (after `yarn build`): `yarn verify:site [OUT_DIR]`. Exits 1 and lists
 * the problems when there are any, and 2 when there is no export to check.
 *
 * Next.js static export layout: https://nextjs.org/docs/app/guides/static-exports
 * (`/a/b` is exported as `a/b.html`, or `a/b/index.html` with `trailingSlash`).
 */

import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { pathToFileURL } from 'node:url';
import { findForbiddenPhrases, internalLinkTargets } from './site-checks';

export interface Problem {
  kind: 'broken-link' | 'broken-anchor' | 'outdated-claim';
  /** The exported page, relative to the export directory. */
  page: string;
  detail: string;
}

function htmlFiles(dir: string): string[] {
  const files: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) files.push(...htmlFiles(full));
    else if (entry.name.endsWith('.html')) files.push(full);
  }
  return files.sort();
}

const isFile = (path: string) => existsSync(path) && statSync(path).isFile();

/** The exported file a site path resolves to, or `undefined`. */
function resolveExported(outDir: string, sitePath: string): string | undefined {
  const segments = decodeURIComponent(sitePath).split('/').filter(Boolean);
  if (segments.some(s => s === '..')) return undefined;
  const base = join(outDir, ...segments);
  const candidates =
    segments.length === 0
      ? [join(outDir, 'index.html')]
      : [base, `${base}.html`, join(base, 'index.html')];
  return candidates.find(isFile);
}

/** The ids the elements of a page carry. */
const idsOf = (html: string) => new Set([...html.matchAll(/\sid="([^"]*)"/g)].map(m => m[1]));

/** A page's visible copy: its markup without scripts, styles and tags. */
function copyOf(html: string): string {
  return html
    .replace(/<script\b[\s\S]*?<\/script>/gi, ' ')
    .replace(/<style\b[\s\S]*?<\/style>/gi, ' ')
    .replace(/<[^>]+>/g, ' ')
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&')
    .replace(/\s+/g, ' ');
}

/** Every problem in the static export at `outDir`. */
export function verifyBuiltSite(outDir: string): Problem[] {
  if (!existsSync(outDir) || !statSync(outDir).isDirectory()) {
    throw new Error(`no static export at ${outDir}: run \`next build\` (yarn build) first`);
  }
  const files = htmlFiles(outDir);
  // An export with no pages has nothing to check; passing it would hide a
  // build that wrote its pages somewhere else.
  if (files.length === 0) {
    throw new Error(`no exported pages under ${outDir}: run \`next build\` (yarn build) first`);
  }
  const problems: Problem[] = [];
  for (const file of files) {
    const page = relative(outDir, file).split(sep).join('/');
    const html = readFileSync(file, 'utf8');
    // Links are read from the markup without scripts, so the React Server
    // Components payload Next.js inlines is not mistaken for links.
    const markup = html.replace(/<script\b[\s\S]*?<\/script>/gi, ' ');

    for (const target of new Set(internalLinkTargets(markup))) {
      const [pathAndQuery, anchor] = target.split('#', 2);
      const path = pathAndQuery.replace(/\?.*$/, '');
      if (path === '') {
        if (anchor && !idsOf(html).has(decodeURIComponent(anchor))) {
          problems.push({ kind: 'broken-anchor', page, detail: target });
        }
        continue;
      }
      const resolved = resolveExported(outDir, path);
      if (!resolved) {
        problems.push({ kind: 'broken-link', page, detail: target });
        continue;
      }
      if (anchor && resolved.endsWith('.html')) {
        if (!idsOf(readFileSync(resolved, 'utf8')).has(decodeURIComponent(anchor))) {
          problems.push({ kind: 'broken-anchor', page, detail: target });
        }
      }
    }

    for (const phrase of findForbiddenPhrases(copyOf(html))) {
      problems.push({ kind: 'outdated-claim', page, detail: phrase });
    }
  }
  return problems;
}

function main(argv: string[]): number {
  const outDir = argv[0] ?? 'out';
  let problems: Problem[];
  try {
    problems = verifyBuiltSite(outDir);
  } catch (error) {
    console.error(`verify-built-site: ${(error as Error).message}`);
    return 2;
  }
  for (const p of problems) console.error(`${p.kind}: ${p.page}: ${p.detail}`);
  const pages = htmlFiles(outDir).length;
  console.log(`verify-built-site: ${pages} pages, ${problems.length} problems`);
  return problems.length === 0 ? 0 : 1;
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) {
  process.exitCode = main(process.argv.slice(2));
}
