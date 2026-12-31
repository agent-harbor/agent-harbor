/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Subprocess adapter for the `oq` Org query/schema CLI.
 *
 * Agent Harbor's TypeScript does not parse Org itself. It runs the `oq` CLI
 * (https://github.com/agent-harbor/oq) and reads its JSON output — the
 * operator decision of 2026-11-08 recorded in
 * `ah-lib/specs/Milestones-Files.md` § "Declarative Org-Document Schema &
 * oq". Rust links the same engine as the `org-query` crate, pinned in
 * `Cargo.lock`; the dev shell builds the CLI from that pin
 * (`nix/packages.nix`, `oq`).
 *
 * The CLI contract this module relies on (oq `docs/contract.md`, `oq --help`):
 *
 * - `oq query <expr> <file.org>` writes one compact JSON value per line and
 *   exits 0; `empty` writes nothing.
 * - `oq validate --schema <schema.toml> <file.org>` writes one JSON report
 *   `{"mode": …, "diagnostics": [{rule_id, severity, line, message}]}`, and
 *   exits 0 when valid or warning-only, 1 when any diagnostic is an error.
 * - Exit 2 is a usage, I/O, expression, malformed-schema or schema-evaluation
 *   error, with text on stderr.
 * - Inputs are files only (no stdin), so in-memory text goes through a
 *   temporary file ({@link withTemporaryOrgFile}).
 *
 * Locating the binary: an explicit `oqPath` option wins, then the `AH_OQ_BIN`
 * environment variable, then `oq` resolved from `PATH` by the operating
 * system. A missing binary is an {@link OqNotFoundError} naming all three.
 */

import { spawnSync } from 'node:child_process';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';

/** Environment variable that names the `oq` executable explicitly. */
export const OQ_BIN_ENV = 'AH_OQ_BIN';

/**
 * Upper bound on one `oq` call's stdout.
 *
 * Node's `spawnSync` default (1 MiB) is smaller than the parsed form of the
 * larger plans in `milestones/`; oq itself refuses sources over 32 MiB, and
 * the parsed JSON of such a source stays well inside this bound.
 */
const MAX_OUTPUT_BYTES = 512 * 1024 * 1024;

/** How to run `oq`. */
export interface OqOptions {
  /** Path (or bare command name) of the `oq` executable; overrides `AH_OQ_BIN` and `PATH`. */
  oqPath?: string;
}

/** One diagnostic of an `oq validate` report. */
export interface OqDiagnostic {
  /** The schema rule that produced it (`title.missing`, `manager-journal-entry.refs`, …). */
  rule_id: string;
  severity: 'error' | 'warning';
  /** One-based source line, or null when the rule reports none. */
  line: number | null;
  message: string;
}

/** The report `oq validate` writes. */
export interface OqValidation {
  /** The schema's matching document mode, or null when the schema declares none. */
  mode: string | null;
  /** Diagnostics in rule order, then selection order. */
  diagnostics: OqDiagnostic[];
}

/** `oq` could not be started because the executable does not exist. */
export class OqNotFoundError extends Error {
  override readonly name = 'OqNotFoundError';

  constructor(public readonly command: string) {
    super(
      `The oq CLI was not found (tried to run "${command}"). Agent Harbor's TypeScript ` +
        'reads Org documents through oq (https://github.com/agent-harbor/oq). Enter the ' +
        `project dev shell (\`nix develop\`), put oq on PATH, or set ${OQ_BIN_ENV} ` +
        'to the oq executable.',
    );
  }
}

/**
 * `oq` ran but did not do what was asked: a usage, I/O, expression or schema
 * error (exit 2), an unexpected exit status, or output that is not the JSON
 * its contract promises. A document that merely fails its schema is NOT this
 * error — that is a successful {@link oqValidate} with error diagnostics.
 */
export class OqError extends Error {
  override readonly name = 'OqError';

  constructor(
    message: string,
    public readonly args: readonly string[],
    public readonly exitCode: number | null,
    public readonly stderr: string,
  ) {
    super(message);
  }
}

/** The executable to run: the option, then `AH_OQ_BIN`, then `oq` from PATH. */
export function resolveOqCommand(options: OqOptions = {}): string {
  if (options.oqPath) return options.oqPath;
  const fromEnv = process.env[OQ_BIN_ENV];
  if (fromEnv && fromEnv.trim().length > 0) return fromEnv;
  return 'oq';
}

interface OqRun {
  status: number;
  stdout: string;
  stderr: string;
}

/** Run oq once, synchronously, and classify start-up failures. */
function runOq(args: readonly string[], options: OqOptions): OqRun {
  const command = resolveOqCommand(options);
  const result = spawnSync(command, args, {
    encoding: 'utf8',
    maxBuffer: MAX_OUTPUT_BYTES,
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  });
  if (result.error) {
    if ((result.error as NodeJS.ErrnoException).code === 'ENOENT') {
      throw new OqNotFoundError(command);
    }
    throw new OqError(
      `oq could not be run (${command}): ${result.error.message}`,
      args,
      result.status,
      result.stderr ?? '',
    );
  }
  if (result.status === null) {
    throw new OqError(
      `oq (${command}) was terminated by signal ${result.signal ?? 'unknown'}`,
      args,
      null,
      result.stderr ?? '',
    );
  }
  return { status: result.status, stdout: result.stdout, stderr: result.stderr };
}

function failure(run: OqRun, args: readonly string[], what: string): OqError {
  const detail = run.stderr.trim() || run.stdout.trim() || '(no output)';
  return new OqError(
    `${what} failed (exit ${run.status}): ${detail}`,
    args,
    run.status,
    run.stderr,
  );
}

/**
 * Evaluate a jq expression over an Org file with `oq query`.
 *
 * @returns every JSON value the expression emitted, in order
 * @throws OqNotFoundError when oq is missing; OqError for exit 2 (an invalid
 *   expression, an unreadable file) or output that is not JSON lines
 */
export function oqQuery(expression: string, orgFile: string, options: OqOptions = {}): unknown[] {
  const args = ['query', expression, orgFile];
  const run = runOq(args, options);
  if (run.status !== 0) throw failure(run, args, `oq query on ${orgFile}`);
  const values: unknown[] = [];
  for (const line of run.stdout.split('\n')) {
    if (line.trim().length === 0) continue;
    try {
      values.push(JSON.parse(line));
    } catch (error) {
      throw new OqError(
        `oq query on ${orgFile} wrote a line that is not JSON: ${(error as Error).message}`,
        args,
        run.status,
        run.stderr,
      );
    }
  }
  return values;
}

/**
 * Validate an Org file against a declarative schema with `oq validate`.
 *
 * A document that violates the schema is a normal result (error
 * diagnostics, oq exit 1). Only a malformed or unevaluable schema, a missing
 * file or a usage error throws.
 *
 * @throws OqNotFoundError when oq is missing; OqError for exit 2 or a report
 *   that disagrees with the exit status
 */
export function oqValidate(
  schemaFile: string,
  orgFile: string,
  options: OqOptions = {},
): OqValidation {
  const args = ['validate', '--schema', schemaFile, orgFile];
  const run = runOq(args, options);
  if (run.status !== 0 && run.status !== 1) {
    throw failure(run, args, `oq validate of ${orgFile} against ${schemaFile}`);
  }
  let report: OqValidation;
  try {
    report = JSON.parse(run.stdout) as OqValidation;
  } catch (error) {
    throw new OqError(
      `oq validate of ${orgFile} wrote a report that is not JSON: ${(error as Error).message}`,
      args,
      run.status,
      run.stderr,
    );
  }
  if (!Array.isArray(report?.diagnostics)) {
    throw new OqError(
      `oq validate of ${orgFile} wrote no diagnostics list`,
      args,
      run.status,
      run.stderr,
    );
  }
  // The exit status and the report must tell the same story; a disagreement
  // means the CLI is not the one this adapter was written against.
  const hasError = report.diagnostics.some(diagnostic => diagnostic.severity === 'error');
  if (hasError !== (run.status === 1)) {
    throw new OqError(
      `oq validate of ${orgFile} exited ${run.status} but reported ${
        hasError ? 'errors' : 'no errors'
      }`,
      args,
      run.status,
      run.stderr,
    );
  }
  return report;
}

/**
 * Run `fn` with `source` written to a private temporary `.org` file, which is
 * removed afterwards whether `fn` returns or throws. oq reads files only, so
 * this is how in-memory text reaches it.
 */
export function withTemporaryOrgFile<T>(source: string, fn: (orgFile: string) => T): T {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-oq-'));
  try {
    const orgFile = path.join(directory, 'document.org');
    fs.writeFileSync(orgFile, source, { encoding: 'utf8', mode: 0o600 });
    return fn(orgFile);
  } finally {
    fs.rmSync(directory, { recursive: true, force: true });
  }
}

/** Where to look for an ah-lib asset, beyond the environment. */
export interface AhLibAssetOptions {
  /** Highest-priority root, like `--ah-lib-overlay` (defaults to `AH_LIB_OVERLAY_DIR`). */
  overlayDir?: string;
  /** Base root, like `--ah-lib` (defaults to `AH_LIB_DIR`). */
  libDir?: string;
}

/**
 * The checkout's `ah-lib/`, located from this module. Both `src/` and `dist/`
 * sit two levels below the repository root, under `js-libs/milestones-file/`.
 */
function checkoutAhLibDir(): string {
  return fileURLToPath(new URL('../../../ah-lib/', import.meta.url));
}

/**
 * Resolve an ah-lib asset (for example `specs/milestones-file.schema.toml`) to
 * a file path, in the order the Rust `ah-lib-loader` uses: the overlay, then
 * the base ah-lib, then this checkout's `ah-lib/`. `ah exec` exports
 * `AH_LIB_OVERLAY_DIR` and `AH_LIB_DIR` from `--ah-lib-overlay`/`--ah-lib`, so
 * a schema overlay applies here exactly as it does to `ah lint`.
 *
 * @throws Error naming every candidate when none exists
 */
export function resolveAhLibAsset(relativePath: string, options: AhLibAssetOptions = {}): string {
  // From the environment only an absolute path counts: a relative one would
  // name a directory in whichever checkout this runs in.
  const fromEnv = (name: string): string | undefined => {
    const value = process.env[name];
    return value && path.isAbsolute(value) ? value : undefined;
  };
  const roots = [
    options.overlayDir ?? fromEnv('AH_LIB_OVERLAY_DIR'),
    options.libDir ?? fromEnv('AH_LIB_DIR'),
    checkoutAhLibDir(),
  ].filter((root): root is string => typeof root === 'string' && root.length > 0);
  const candidates = roots.map(root => path.join(root, relativePath));
  const found = candidates.find(candidate => fs.existsSync(candidate));
  if (!found) {
    throw new Error(
      `ah-lib asset not found: ${relativePath}\nlooked in:\n${candidates
        .map(candidate => `  ${candidate}`)
        .join('\n')}`,
    );
  }
  return found;
}
