/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The naming rules the generation commands infer paths with. Both are
 * specified prose rules rather than conveniences, so they live here where they
 * can be tested directly:
 *
 *  - `deriveProjectName` — `ah spec`'s project-directory name.
 *  - `kebabStemFromGoal` / `inferOutputPath` — `ah plan`'s output filename,
 *    per `specs/Public/Iterative-Planning.md` §"Output path".
 */

/** Words dropped before taking a project name from a description. */
const PROJECT_NAME_STOP_WORDS = new Set([
  'a',
  'an',
  'the',
  'me',
  'my',
  'for',
  'to',
  'of',
  'in',
  'on',
  'with',
  'and',
  'or',
  'build',
  'create',
  'make',
  'develop',
  'implement',
]);

/**
 * Derive a project directory name from a free-form description: the first
 * three substantive words, lowercased and hyphen-joined.
 */
export function deriveProjectName(description: string): string {
  const words = description
    .split(/\s+/)
    .filter(word => word.length > 0 && !PROJECT_NAME_STOP_WORDS.has(word.toLowerCase()))
    .slice(0, 3);

  if (words.length === 0) return 'project';

  return words
    .map(word =>
      word
        .toLowerCase()
        .split('')
        .filter(c => /[\p{L}\p{N}]/u.test(c) || c === '-')
        .join(''),
    )
    .join('-');
}

/** Leading verb phrases stripped when inferring a plan filename. */
const INFER_VERB_PREFIXES = ['add', 'implement', 'introduce', 'build', 'plan', 'design'];

/** Filler dropped before counting "substantive" words. */
const INFER_STOPWORDS = new Set([
  'a',
  'an',
  'the',
  'for',
  'of',
  'to',
  'with',
  'and',
  'or',
  'in',
  'on',
  'at',
  'by',
]);

/** Maximum length of the kebab-cased portion, before the suffix. */
const INFER_MAX_LEN = 60;
/** The spec's "4-7 substantive words" window, using the upper bound. */
const INFER_MAX_WORDS = 7;

/** Suffix on every inferred milestone path. */
export const MILESTONES_SUFFIX = '.milestones.org';

/**
 * Normalise one goal token into the kebab alphabet: lowercase ASCII
 * alphanumerics and `-`.
 *
 * Punctuation and non-ASCII letters are dropped WITHOUT inserting a boundary,
 * so `"Postgres"` stays one word rather than splitting on its quotes.
 */
function normaliseToken(token: string): string {
  let out = '';
  let prevDash = false;
  for (const c of token) {
    if (/[a-zA-Z0-9]/.test(c)) {
      out += c.toLowerCase();
      prevDash = false;
    } else if ((c === '-' || c === '_' || /\s/.test(c)) && !prevDash && out.length > 0) {
      out += '-';
      prevDash = true;
    }
  }
  return out.replace(/^-+|-+$/g, '');
}

/**
 * Build the kebab-cased filename stem from a free-form goal.
 *
 * Strips one leading verb, drops stopwords, takes up to seven substantive
 * words, and truncates at a `-` boundary so the name never ends mid-word.
 */
export function kebabStemFromGoal(goal: string): string {
  const trimmed = goal.trim();
  if (trimmed.length === 0) return '';

  // Hyphenated compounds like `per-tenant` stay one token.
  const tokens = trimmed.split(/\s+/);
  if (tokens.length > 0 && INFER_VERB_PREFIXES.includes(tokens[0].toLowerCase())) {
    tokens.shift();
  }

  const words: string[] = [];
  for (const token of tokens) {
    if (INFER_STOPWORDS.has(token.toLowerCase())) continue;
    const normalised = normaliseToken(token);
    if (normalised.length === 0) continue;
    words.push(normalised);
    if (words.length >= INFER_MAX_WORDS) break;
  }

  let stem = words.join('-');
  while (stem.includes('--')) stem = stem.replace(/--/g, '-');
  stem = stem.replace(/^-+|-+$/g, '');

  if (stem.length <= INFER_MAX_LEN) return stem;

  const window = stem.slice(0, INFER_MAX_LEN);
  const boundary = window.lastIndexOf('-');
  const cutoff = boundary > 0 ? boundary : INFER_MAX_LEN;
  return stem.slice(0, cutoff).replace(/^-+|-+$/g, '');
}

/** The inferred milestone filename for a goal (no directory). */
export function inferOutputFilename(goal: string): string {
  const stem = kebabStemFromGoal(goal) || 'plan';
  return `${stem}${MILESTONES_SUFFIX}`;
}

/** Candidate filenames for a goal: the inferred name, then `-2`, `-3`, … */
export function* collisionCandidates(goal: string): Generator<string> {
  const stem = kebabStemFromGoal(goal) || 'plan';
  yield `${stem}${MILESTONES_SUFFIX}`;
  for (let n = 2; n <= 999; n++) {
    yield `${stem}-${n}${MILESTONES_SUFFIX}`;
  }
}
