/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Checks shared by this site's render tests and its built-site check
 * (`scripts/verify-built-site.ts`): the phrases public copy must not use, and
 * how an internal link is resolved to a page of the site.
 *
 * Node-only (it reads the file system); no page imports it.
 */

import { existsSync, statSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join } from 'node:path';

/** A phrase public copy must not use, and why. */
export interface ForbiddenPhrase {
  pattern: RegExp;
  reason: string;
}

/**
 * Names and flags Agent Harbor no longer uses. The glossary records each
 * former name; the CLI reference records each deprecated flag.
 */
export const legacyTerms: ForbiddenPhrase[] = [
  { pattern: /\bAgentFS\b/, reason: 'former name of AgentHarborFS' },
  {
    pattern: /--sandbox-type\b/,
    reason: 'deprecated flag; use --sandbox-profile <NAME>',
  },
  {
    // Bubblewrap is retired as an engine of Agent Harbor's; it may still be
    // named as the thing a comparison is made against.
    pattern: /\b(?:bwrap|bubblewrap)[- ](?:based|backed|powered)\b/i,
    reason: 'the Linux sandbox runs on no external sandbox binary',
  },
  { pattern: /\bSecure-Dynamic\b/i, reason: 'internal mode name; say "dynamic mode"' },
  { pattern: /\baccess point\b/i, reason: 'former name of a server' },
  { pattern: /\benrolled agent\b/i, reason: 'former name of an executor' },
];

/**
 * Claims the shipped product does not back: superlatives nobody measured,
 * timings no benchmark records, and guarantees no sandbox can give.
 */
export const unbackedClaims: ForbiddenPhrase[] = [
  { pattern: /\bfirst (?:execution environment|sandbox)\b/i, reason: 'unmeasurable superlative' },
  { pattern: /\bzero security compromises?\b/i, reason: 'absolute guarantee' },
  { pattern: /\bcompletely (?:protected|secure)\b/i, reason: 'absolute guarantee' },
  { pattern: /\bcryptographically auditable\b/i, reason: 'not shipped for sandbox events' },
  { pattern: /\bmicro-?seconds?\b/i, reason: 'no benchmark records this timing' },
  {
    pattern: /(?:<|&lt;|under|less than)\s*10\s*(?:ms|milliseconds)\b/i,
    reason: 'no benchmark records this timing',
  },
  {
    pattern: /(?:&gt;|>)?\s*\b\d+\s*x\s+(?:faster|less|smaller|cheaper)\b/i,
    reason: 'no benchmark records this ratio',
  },
  {
    // The Windows session Job Object is created with its default
    // configuration and sets no process, memory or CPU limit.
    pattern: /Job Objects?\b[^<.]*\blimits|\blimits\b[^<.]*\bJob Objects?/i,
    reason: 'Windows applies no resource limits',
  },
  {
    pattern: /AppContainer[^<.]*\b(?:opt-in|hardened mode)\b/i,
    reason: 'AppContainer mode cannot be selected',
  },
  {
    // Windows isolates with user-mode hooks, and a local launch is no VM.
    pattern: /\bkernel[- ]enforced\b|\bkernel(?:\/VM)? sandbox(?:ed|es|ing)?\b/i,
    reason: 'not every sandbox is enforced by the kernel',
  },
  { pattern: /\bno publicly known (?:sandbox )?escapes?\b/i, reason: 'a goal, not a result' },
];

/** Every forbidden phrase found in `text`, as `"<match>" (<reason>)`. */
export function findForbiddenPhrases(text: string): string[] {
  const found: string[] = [];
  for (const { pattern, reason } of [...legacyTerms, ...unbackedClaims]) {
    const match = text.match(pattern);
    if (match) found.push(`"${match[0]}" (${reason})`);
  }
  return found;
}

/**
 * The internal link targets in a piece of markup: every `href` and `src` that
 * starts with `/` (not `//`) or `#`. External, `mailto:` and `data:` targets
 * are left to the external link check.
 */
export function internalLinkTargets(markup: string): string[] {
  const targets: string[] = [];
  for (const [, value] of markup.matchAll(/\s(?:href|src)="([^"]*)"/g)) {
    const target = value.replace(/&amp;/g, '&');
    if ((target.startsWith('/') && !target.startsWith('//')) || target.startsWith('#')) {
      targets.push(target);
    }
  }
  return targets;
}

const asPath = (dir: URL | string) => (typeof dir === 'string' ? dir : fileURLToPath(dir));
const isFile = (path: string) => existsSync(path) && statSync(path).isFile();

/**
 * Whether a site path (`/security`, `/security/`, `/logo.png`, with or without
 * a query or anchor) names a page of the source tree — an `app/<path>/page.tsx`
 * (or `.ts`, `.mdx`) — or a file under `public/`.
 */
export function routeExists(
  target: string,
  appDir: URL | string,
  publicDir: URL | string,
): boolean {
  const path = decodeURIComponent(target.replace(/[?#].*$/, '')).replace(/\/+$/, '');
  const segments = path.split('/').filter(Boolean);
  if (segments.some(s => s === '..')) return false;
  const app = asPath(appDir);
  for (const page of ['page.tsx', 'page.ts', 'page.mdx']) {
    if (isFile(join(app, ...segments, page))) return true;
  }
  return segments.length > 0 && isFile(join(asPath(publicDir), ...segments));
}
