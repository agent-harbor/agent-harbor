/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The client side of `ah review step <op>` — how the review loop reaches the
 * machinery it composes.
 *
 * Each step is one `ah` process doing one mechanical thing
 * (`crates/ah-cli/src/review/step.rs` lists them). The contract has three
 * channels, and each is chosen for what can and cannot be trusted on it:
 *
 * - **argv** carries the invocation's own flags, forwarded verbatim, so every
 *   step sees exactly what the operator typed, plus the step's own flags;
 * - **stdin** carries structured input — reviewer plans, verdicts, phase
 *   states — straight from this loop's memory. Never a file in the run
 *   directory: reviewers can write there, and a plan read back from it would be
 *   a launch command a reviewer chose;
 * - a **result file** in a directory only this process can read carries the
 *   step's structured answer, `{"ok": true, …}` or `{"ok": false, "error"}`.
 *
 * stdout and stderr are inherited, so everything the machinery prints — the
 * banner, a reviewer's console, the coordinator merge's instructions, the
 * session report's verdict — reaches the operator's terminal exactly as it
 * always has.
 */

import { spawn } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import { ahBinary } from './ask.js';

/** A step's structured answer. */
export interface StepResult {
  ok: boolean;
  error?: string;
  [key: string]: unknown;
}

/** A step that ran and failed, carrying the machinery's own words. */
export class ReviewStepError extends Error {
  constructor(
    readonly op: string,
    message: string,
  ) {
    super(message);
    this.name = 'ReviewStepError';
  }
}

/** What every step of one run is invoked with. */
export interface ReviewStepContext {
  /** `changes` or `codebase`. */
  mode: string;
  /** `--target=…` and `--path=…`. */
  subjectFlags: string[];
  /** The invocation's flags, forwarded to every step. */
  commonFlags: string[];
  /** The operator's `--ah-lib`, so a step renders prompts from the same tree. */
  ahLibBase?: string;
  /** The operator's (or the project's) `--ah-lib-overlay`. */
  ahLibOverlay?: string;
}

let resultDir: string | undefined;

/** The private directory step results are written to, created on first use. */
function privateResultDir(): string {
  if (!resultDir) {
    resultDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-review-loop-'));
    try {
      fs.chmodSync(resultDir, 0o700);
    } catch {
      // Platforms without POSIX permission bits.
    }
    const dir = resultDir;
    process.once('exit', () => {
      try {
        fs.rmSync(dir, { recursive: true, force: true });
      } catch {
        // Best effort: a leftover empty temp directory is not worth failing on.
      }
    });
  }
  return resultDir;
}

let resultCounter = 0;

/**
 * Run `ah review step <op>` and return its result, whether it succeeded or
 * not. Use {@link runStep} for a step whose failure ends what the loop was
 * doing.
 */
export async function tryStep(
  context: ReviewStepContext,
  op: string,
  flags: string[] = [],
  input?: unknown,
): Promise<StepResult> {
  const resultFile = path.join(privateResultDir(), `${process.pid}-${++resultCounter}-${op}.json`);
  const globalFlags: string[] = [];
  if (context.ahLibBase) globalFlags.push(`--ah-lib=${context.ahLibBase}`);
  if (context.ahLibOverlay) globalFlags.push(`--ah-lib-overlay=${context.ahLibOverlay}`);
  const argv = [
    ...globalFlags,
    'review',
    'step',
    op,
    `--mode=${context.mode}`,
    ...context.subjectFlags,
    ...context.commonFlags,
    ...flags,
    `--result-file=${resultFile}`,
  ];
  const code = await new Promise<number>((resolve, reject) => {
    const child = spawn(ahBinary(), argv, { stdio: ['pipe', 'inherit', 'inherit'] });
    child.on('error', err =>
      reject(new ReviewStepError(op, `failed to run \`ah review step ${op}\`: ${err.message}`)),
    );
    child.on('close', status => resolve(status ?? 1));
    // A step that never reads its stdin closes the pipe; that is not a failure
    // of the step.
    child.stdin.on('error', () => undefined);
    child.stdin.end(input === undefined ? '' : JSON.stringify(input));
  });
  let raw: string | undefined;
  try {
    raw = fs.readFileSync(resultFile, 'utf8');
  } catch {
    raw = undefined;
  }
  try {
    fs.rmSync(resultFile, { force: true });
  } catch {
    // Already gone.
  }
  if (raw === undefined) {
    return {
      ok: false,
      error: `\`ah review step ${op}\` exited ${code} without reporting a result`,
    };
  }
  try {
    return JSON.parse(raw) as StepResult;
  } catch (err) {
    return {
      ok: false,
      error: `\`ah review step ${op}\` reported an unreadable result: ${(err as Error).message}`,
    };
  }
}

/** Run a step and return its result, throwing {@link ReviewStepError} on failure. */
export async function runStep(
  context: ReviewStepContext,
  op: string,
  flags: string[] = [],
  input?: unknown,
): Promise<StepResult> {
  const result = await tryStep(context, op, flags, input);
  if (!result.ok) {
    throw new ReviewStepError(op, result.error ?? `\`ah review step ${op}\` failed`);
  }
  return result;
}
