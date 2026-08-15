/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * When `--loop program` may run the artifact it finds at `.ah/task-loop.mjs`.
 *
 * The mode's shape is "the Manager authors a deterministic loop program, and
 * that program then runs" (`specs/Public/Adaptive-Execution-Loops.milestones.org`
 * line 21), and the artifact is deliberately persisted so a human can read it and
 * so an operator's edits to it survive a re-run. Both of those make the run step
 * read a file rather than a value it just produced — and that file is an ordinary
 * path in the workspace. A program committed to the repository, or left by a
 * previous campaign, sits exactly there, and running it hands it the run's
 * task-scoped SDK credential.
 *
 * So authorship is recorded rather than assumed. The loop writes a provenance
 * record when it authors a program; silent reuse requires that record to exist
 * and to name the same campaign. Anything else is refused until the operator
 * accepts it with `--allow-unverified-program`.
 *
 * Separated from the loop script because a loop script runs on import, which
 * makes anything defined inside one unreachable from a test that is not willing
 * to run the whole campaign — the same split `smart/implement-decision.ts` makes.
 */

import * as crypto from 'crypto';
import * as fs from 'fs';
import * as path from 'path';

/** What the loop records about a program it authored. */
export interface Provenance {
  /** The campaign it was authored for — see {@link campaignFingerprint}. */
  campaign: string;
  /** The digest of the program as authored, before any hand edits. */
  sha256: string;
  authoredAt: string;
}

/**
 * The campaign an authored program belongs to.
 *
 * The plan and the milestone selection, and nothing else. A program written to
 * close `M3` of one plan is not a program for `M7` of another, even though both
 * runs would find it at the same path. The agent knobs — which model, how many
 * retries — legitimately vary between runs of the SAME campaign, so putting them
 * in here would refuse reuse over changes that do not affect what the program is
 * for.
 */
export function campaignFingerprint(milestoneFile: string, milestoneIds: string[]): string {
  const file = path.resolve(milestoneFile).split(path.sep).join('/');
  return `${file}::${milestoneIds.join(',')}`;
}

export function digestOf(source: string): string {
  return crypto.createHash('sha256').update(source, 'utf8').digest('hex');
}

/**
 * Read the provenance record beside an artifact.
 *
 * A missing, unreadable or structurally wrong record is NO record — it must not
 * decay into a permissive default, because the whole point of the record is that
 * its absence is the thing being detected.
 */
export function readProvenance(provenancePath: string): Provenance | null {
  if (!fs.existsSync(provenancePath)) return null;
  try {
    const parsed = JSON.parse(fs.readFileSync(provenancePath, 'utf8')) as Partial<Provenance>;
    if (typeof parsed.campaign === 'string' && typeof parsed.sha256 === 'string') {
      return {
        campaign: parsed.campaign,
        sha256: parsed.sha256,
        authoredAt: parsed.authoredAt ?? '',
      };
    }
  } catch {
    /* an unparseable record is no record */
  }
  return null;
}

/** Write the record for a program this run just authored. */
export function writeProvenance(provenancePath: string, campaign: string, source: string): void {
  const record: Provenance = {
    campaign,
    sha256: digestOf(source),
    authoredAt: new Date().toISOString(),
  };
  fs.writeFileSync(provenancePath, `${JSON.stringify(record, null, 2)}\n`);
}

/**
 * Why an existing artifact may not simply be run, or `null` when it may.
 *
 * Content drift is deliberately NOT an objection: a hand-edited program is the
 * thing this mode exists to make possible, and refusing it would defeat the
 * reuse the artifact is persisted for. What is an objection is not knowing who
 * wrote it, or knowing it was written for something else.
 */
export function reuseObjection(provenance: Provenance | null, campaign: string): string | null {
  if (!provenance) {
    return (
      'it carries no provenance record, so nothing here authored it — it may be a program ' +
      'committed to this repository, left by another tool, or written by anything with ' +
      'write access to the workspace'
    );
  }
  if (provenance.campaign !== campaign) {
    return `it was authored for a different campaign (${provenance.campaign})`;
  }
  return null;
}

/** Whether an artifact has been edited since the loop authored it. */
export function hasBeenEdited(provenance: Provenance | null, source: string): boolean {
  return provenance !== null && provenance.sha256 !== digestOf(source);
}

/**
 * Print the program that is about to run, indented.
 *
 * The indent is not cosmetic. `crates/ah-cli/src/exec_cmd.rs` reads a loop
 * script's stdout for `@run-script` / `@launch-supervisor` directives, so
 * echoing at column zero a program that happens to contain such a line would let
 * the *text* of a program issue engine directives before the program itself ran.
 */
export function echoProgram(source: string, log: (line: string) => void = console.log): void {
  log('---- BEGIN LOOP PROGRAM ----');
  for (const line of source.split('\n')) log(`  ${line}`);
  log('---- END LOOP PROGRAM ----');
}
