/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * When `--loop program` may run the artifact it finds at
 * `.ah/program-authoring/task-loop.mjs`.
 *
 * The mode's shape is "the Manager authors a deterministic loop program, and
 * that program then runs" (`milestones/Adaptive-Execution-Loops.milestones.org`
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

import { spawnSync } from 'child_process';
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

/** Arguments persisted into the authored-program handoff directive. */
export function programExecutionArguments(
  milestoneFile: string,
  milestoneIds: string[],
  sessionTimeoutMs?: number,
): string[] {
  return [
    `--file=${milestoneFile}`,
    `--milestones=${milestoneIds.join(',')}`,
    ...(sessionTimeoutMs === undefined ? [] : [`--timeout=${sessionTimeoutMs}`]),
  ];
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
 * The environment variables whose VALUES are live credentials for this run.
 *
 * `ah exec` hands a script a REST credential only when the user gave one
 * explicitly, as `AH_API_KEY` or `AH_BEARER` by its scheme.
 *
 * Only the values are secret; the names are in the prompt on purpose, because a
 * program is supposed to read them from the environment rather than hold them.
 */
const CREDENTIAL_ENV = ['AH_SDK_TOKEN', 'AH_API_KEY', 'AH_BEARER'];

/**
 * Why an authored program may not be persisted or run, or `null` when it may.
 *
 * The `program` mode defect M11 found is a live credential ending up in a file:
 * the artifact is written into the workspace and read by whoever can read the
 * workspace, so a Manager that helpfully inlined `AH_SDK_TOKEN` rather than
 * reading it at run time would leave the task's credential on disk — and, in a
 * repository whose ignore rules do not cover it, in a commit.
 *
 * The check is on the VALUE, not on the name. A program that says
 * `process.env.AH_SDK_TOKEN` is doing exactly what it was told to do; a program
 * whose source contains what that variable currently holds is not.
 *
 * Short values are ignored rather than matched, because a credential of two or
 * three characters is a test fixture and matching it would reject any program
 * containing that substring anywhere.
 */
export function credentialObjection(
  source: string,
  env: NodeJS.ProcessEnv = process.env,
): string | null {
  for (const name of CREDENTIAL_ENV) {
    const value = env[name];
    if (value && value.length >= 8 && source.includes(value)) {
      return (
        `it embeds the literal value of ${name}. Read it from the environment the engine ` +
        `exports (\`process.env.${name}\`) instead — the value in a file outlives the run ` +
        'that minted it'
      );
    }
  }
  return null;
}

/**
 * Whether git in `workspace` would carry `target` into a commit.
 *
 * Two questions, because they fail differently. A path git already TRACKS is in
 * the repository now; a path git merely does not ignore is one `git add -A`
 * away from being in it. Both are refusals for a file this loop is about to
 * fill with a generated program and hand a task-scoped credential to.
 *
 * A workspace that is not a repository at all has nothing to commit to, and
 * `null` is the honest answer there rather than a refusal.
 */
export function trackedPathObjection(workspace: string, target: string): string | null {
  const relative = path.relative(workspace, target).split(path.sep).join('/');
  const git = (args: string[]): { status: number | null } =>
    spawnSync('git', args, { cwd: workspace, encoding: 'utf8' });

  const inRepo = git(['rev-parse', '--is-inside-work-tree']);
  if (inRepo.status !== 0) return null;

  if (git(['ls-files', '--error-unmatch', '--', relative]).status === 0) {
    return `\`${relative}\` is tracked by git, so the authored program would be committed`;
  }
  if (git(['check-ignore', '--quiet', '--', relative]).status !== 0) {
    return (
      `\`${relative}\` is not ignored by git, so the authored program would be swept into ` +
      "the campaign's own commits"
    );
  }
  return null;
}

/**
 * Make the authoring directory unrepresentable in a commit, by construction.
 *
 * Refusing a workspace whose ignore rules do not cover `.ah/` would be correct
 * and useless: it would break every repository that has not heard of this tool,
 * over a file this tool creates. Writing the rule is the fix — a `.gitignore`
 * holding `*` ignores the whole directory including itself, and git honours a
 * `.gitignore` that its own rules ignore.
 */
export function excludeFromGit(dir: string): void {
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, '.gitignore'),
    '# The authored loop program is a run artifact, never a repository file.\n*\n',
  );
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
