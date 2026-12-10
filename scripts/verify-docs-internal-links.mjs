#!/usr/bin/env node
/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Checks the internal cross-references of every page of docs.agent-harbor.com.
 *
 * lychee checks the external links, but it cannot resolve a root-relative
 * link such as `/features/sandboxing` in an MDX source (it reports
 * `InvalidPathToUri` and moves on), so a page could link to a route that does
 * not exist and every gate would pass. This check resolves each internal link
 * against the Next.js `app/` route tree:
 *
 * - `/a/b` (or a path relative to the page) must be a route: a directory with
 *   a `page.mdx`, `page.tsx` or `page.jsx`. Static files under `public/`
 *   (`/llms.txt`, `/_pagefind/...`) are accepted too.
 * - `/a/b#frag` (or `#frag` on the same page) must also name a heading of the
 *   target page, by the slug Nextra gives it (github-slugger rules, `-1`,
 *   `-2`, ... for repeats) or by an explicit `[#id]` heading id.
 *
 * Links are read from Markdown link syntax (`[text](url)`), `href="..."` and
 * `href: '...'` (in `_meta.ts`, which is not an MDX page and is checked for
 * routes only). Fenced code blocks and inline code are not links.
 *
 * Usage: node scripts/verify-docs-internal-links.mjs [APP_DIR]
 * Exits 1 and lists every broken reference, 0 otherwise.
 */

import { readFile, readdir, stat } from 'node:fs/promises';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

const scriptDir = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(scriptDir, '..');
const defaultApp = path.join(repoRoot, 'apps/docs.agent-harbor.com/app');

const PAGE_FILES = ['page.mdx', 'page.tsx', 'page.jsx'];

async function exists(p) {
  try {
    await stat(p);
    return true;
  } catch {
    return false;
  }
}

async function listPages(dir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...(await listPages(full)));
    else if (entry.name === 'page.mdx') out.push(full);
  }
  return out;
}

/** Strip fenced code blocks and inline code: their contents are not links. */
export function stripCode(mdx) {
  return mdx
    .replace(/^\s*(```+|~~~+)[^\n]*\n[\s\S]*?^\s*\1\s*$/gm, match => match.replace(/[^\n]/g, ' '))
    .replace(/`[^`\n]*`/g, match => ' '.repeat(match.length));
}

/**
 * The slug github-slugger (which Nextra uses for heading ids) gives `text`:
 * lower case, punctuation other than `-` and `_` removed, spaces to `-`.
 */
export function slug(text) {
  return text
    .toLowerCase()
    .replace(/[^\p{L}\p{M}\p{N}\p{Pc}\- ]/gu, '')
    .replace(/ /g, '-');
}

/** The plain text of a Markdown heading (links to their text, code unquoted). */
function headingText(raw) {
  return raw
    .replace(/\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/`([^`]*)`/g, '$1')
    .replace(/\*\*([^*]*)\*\*/g, '$1')
    .replace(/\*([^*]*)\*/g, '$1')
    .replace(/<[^>]+>/g, '')
    .trim();
}

/** Every anchor a page defines: heading slugs (with repeats) and `[#id]`s. */
export function anchorsOf(mdx) {
  const anchors = new Set();
  const counts = new Map();
  const text = mdx.replace(/^\s*(```+|~~~+)[^\n]*\n[\s\S]*?^\s*\1\s*$/gm, '');
  for (const m of text.matchAll(/^#{1,6}\s+(.+?)\s*#*\s*$/gm)) {
    let heading = m[1];
    const custom = heading.match(/\s*\[#([^\]]+)\]\s*$/);
    if (custom) {
      anchors.add(custom[1]);
      heading = heading.slice(0, custom.index);
      continue;
    }
    const base = slug(headingText(heading));
    const seen = counts.get(base) ?? 0;
    counts.set(base, seen + 1);
    anchors.add(seen === 0 ? base : `${base}-${seen}`);
  }
  for (const m of mdx.matchAll(/\bid=["']([^"']+)["']/g)) anchors.add(m[1]);
  return anchors;
}

/** Internal link targets in a page: `{target, line}`. */
export function internalLinks(mdx) {
  const links = [];
  const text = stripCode(mdx);
  const lineOf = index => text.slice(0, index).split('\n').length;
  const push = (url, index) => {
    if (/^[a-z][a-z0-9+.-]*:/i.test(url) || url.startsWith('//')) return; // external
    if (url === '') return;
    links.push({ target: url, line: lineOf(index) });
  };
  for (const m of text.matchAll(/\]\(\s*<?([^)\s>]+)>?(?:\s+"[^"]*")?\s*\)/g)) push(m[1], m.index);
  for (const m of text.matchAll(/\bhref=\{?["']([^"']+)["']\}?/g)) push(m[1], m.index);
  return links;
}

/** Resolve a link target against the page's route. */
function resolveRoute(appDir, pageFile, target) {
  const [pathPart, fragment = null] = target.split('#');
  const pageRoute = '/' + path.relative(appDir, path.dirname(pageFile)).split(path.sep).join('/');
  let route;
  if (pathPart === '') route = pageRoute;
  else if (pathPart.startsWith('/')) route = pathPart;
  else route = path.posix.normalize(path.posix.join(pageRoute.replace(/\/?$/, '/'), pathPart));
  route = route.replace(/\/+$/, '') || '/';
  return { route, fragment };
}

export async function checkSite(appDir = defaultApp) {
  const publicDir = path.join(path.dirname(appDir), 'public');
  const pages = await listPages(appDir);
  const anchorCache = new Map();
  const findings = [];

  const routeDir = route => path.join(appDir, ...route.split('/').filter(Boolean));
  const routePage = async route => {
    for (const name of PAGE_FILES) {
      const file = path.join(routeDir(route), name);
      if (await exists(file)) return file;
    }
    return null;
  };

  for (const page of pages) {
    const mdx = await readFile(page, 'utf8');
    for (const { target, line } of internalLinks(mdx)) {
      const { route, fragment } = resolveRoute(appDir, page, target);
      const label = `${path.relative(repoRoot, page)}:${line}`;
      const targetPage = await routePage(route);
      if (!targetPage) {
        if (await exists(path.join(publicDir, ...route.split('/').filter(Boolean)))) continue;
        findings.push(`${label}: ${target} does not resolve to a docs route`);
        continue;
      }
      if (!fragment) continue;
      if (!targetPage.endsWith('.mdx')) continue; // anchors of TSX pages are not parsed
      if (!anchorCache.has(targetPage)) {
        anchorCache.set(targetPage, anchorsOf(await readFile(targetPage, 'utf8')));
      }
      if (!anchorCache.get(targetPage).has(decodeURIComponent(fragment))) {
        findings.push(`${label}: ${target} names no heading #${fragment} on ${route}`);
      }
    }
  }

  // Navigation entries: every `_meta.ts` key that is not hidden or external
  // must be a route (a page or a folder of pages).
  for (const meta of await listMeta(appDir)) {
    const source = await readFile(meta, 'utf8');
    for (const m of source.matchAll(/href:\s*['"](\/[^'"]*)['"]/g)) {
      const { route } = resolveRoute(appDir, meta, m[1]);
      if (!(await routePage(route)) && !(await exists(routeDir(route)))) {
        findings.push(`${path.relative(repoRoot, meta)}: navigation href ${m[1]} is not a route`);
      }
    }
  }
  return { findings, pages: pages.length };
}

async function listMeta(dir) {
  const out = [];
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) out.push(...(await listMeta(full)));
    else if (/^_meta\.(ts|tsx|js|jsx)$/.test(entry.name)) out.push(full);
  }
  return out;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const appDir = process.argv[2] ? path.resolve(process.argv[2]) : defaultApp;
  checkSite(appDir)
    .then(({ findings, pages }) => {
      if (findings.length > 0) {
        for (const finding of findings) console.error(finding);
        console.error(`${findings.length} broken internal reference(s) in ${pages} pages.`);
        process.exit(1);
      }
      console.log(`Internal references of ${pages} docs pages resolve.`);
    })
    .catch(error => {
      console.error(error);
      process.exit(1);
    });
}
