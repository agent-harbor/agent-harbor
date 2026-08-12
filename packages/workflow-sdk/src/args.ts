/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/** A parsed flag value: a string, a repeated string list, or a bare boolean. */
export type FlagValue = string | string[] | true;

export interface ParsedArgs {
  /** Every parsed flag, keyed without the leading `--`. */
  flags: Record<string, FlagValue>;
  /** Positional arguments, in order. */
  positional: string[];
}

/**
 * Flags that never take a value.
 *
 * Without this list, `--dry-run "Add sharding"` would read the goal as the
 * value of `--dry-run` and leave no positional behind — the spaced form is
 * only unambiguous if the parser knows which flags are switches. Every switch
 * used by an `ah-lib` loop or workflow router belongs here; anything else is
 * assumed to take a value.
 */
export const DEFAULT_BOOLEAN_FLAGS: readonly string[] = [
  'all',
  'allow-login',
  'deep',
  'dry-run',
  'force',
  'json',
  'no-auto-halt',
  'no-final-review',
  'no-sandbox',
  'no-stream',
  'non-interactive',
  'only-agents',
  'parallel-tracks',
  'pin-agent',
  'quick',
  'review',
  'review-only',
  'sandbox',
  'skip-gate',
  'stream',
  'until-converged',
  'verbose',
  'with-agents',
];

export interface ParseArgsOptions {
  /** Additional switch names, on top of {@link DEFAULT_BOOLEAN_FLAGS}. */
  booleans?: Iterable<string>;
}

/**
 * Parse an argv tail into flags and positionals.
 *
 * Both spellings are accepted for a value-carrying flag — `--name value` and
 * `--name=value` — because the workflow routers emit the `=` form while
 * hand-written invocations tend to use the spaced form. A flag repeated more
 * than once collects into an array, so `--reviewers a --reviewers b` does not
 * lose `a`. A bare `--` terminates flag parsing; everything after it is
 * positional.
 */
export function parseArgs(argv: string[], options: ParseArgsOptions = {}): ParsedArgs {
  const booleans = new Set<string>([...DEFAULT_BOOLEAN_FLAGS, ...(options.booleans ?? [])]);
  const flags: Record<string, FlagValue> = {};
  const positional: string[] = [];
  let flagsDone = false;

  const record = (name: string, value: string | true): void => {
    const existing = flags[name];
    if (existing === undefined) {
      flags[name] = value;
      return;
    }
    if (value === true) {
      return;
    }
    if (Array.isArray(existing)) {
      existing.push(value);
    } else if (existing === true) {
      flags[name] = value;
    } else {
      flags[name] = [existing, value];
    }
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];

    if (flagsDone || !arg.startsWith('--')) {
      positional.push(arg);
      continue;
    }
    if (arg === '--') {
      flagsDone = true;
      continue;
    }

    const body = arg.slice(2);
    const eq = body.indexOf('=');
    if (eq >= 0) {
      record(body.slice(0, eq), body.slice(eq + 1));
      continue;
    }

    // `--name value` — but only for a flag that takes one, and only when the
    // next token is not itself a flag.
    const next = argv[i + 1];
    if (!booleans.has(body) && next !== undefined && !next.startsWith('--')) {
      record(body, next);
      i++;
    } else {
      record(body, true);
    }
  }

  return { flags, positional };
}

/** The flag's value as a string, or `fallback` when unset or boolean. */
export function flagString(args: ParsedArgs, name: string, fallback: string): string {
  const value = args.flags[name];
  if (typeof value === 'string') return value;
  if (Array.isArray(value) && value.length > 0) return value[value.length - 1];
  return fallback;
}

/** The flag's value as a string, or `undefined` when unset or boolean. */
export function flagOptional(args: ParsedArgs, name: string): string | undefined {
  const value = args.flags[name];
  if (typeof value === 'string') return value;
  if (Array.isArray(value) && value.length > 0) return value[value.length - 1];
  return undefined;
}

/** Whether the flag was given at all (in any form). */
export function flagBool(args: ParsedArgs, name: string): boolean {
  return args.flags[name] !== undefined;
}

/**
 * The flag's values as a list. Repeats accumulate, and a single value is
 * additionally split on commas so `--reviewers a,b` and `--reviewers a
 * --reviewers b` mean the same thing. Empty entries are dropped.
 */
export function flagList(args: ParsedArgs, name: string): string[] {
  const value = args.flags[name];
  if (value === undefined || value === true) return [];
  const raw = Array.isArray(value) ? value : [value];
  return raw
    .flatMap(entry => entry.split(','))
    .map(entry => entry.trim())
    .filter(entry => entry.length > 0);
}

/**
 * The flag's value parsed as a non-negative integer.
 *
 * Throws on a value that is present but not a number, so a typo surfaces
 * immediately rather than silently falling back to the default.
 */
export function flagNumber(args: ParsedArgs, name: string, fallback: number): number {
  const raw = flagOptional(args, name);
  if (raw === undefined) return fallback;
  const parsed = Number(raw);
  if (!Number.isFinite(parsed)) {
    throw new Error(`--${name} expects a number, got '${raw}'`);
  }
  return parsed;
}
