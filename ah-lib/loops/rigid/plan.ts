/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah plan new` — milestone-plan generation.
 *
 * The pipeline, in order: resolve the goal (opening `$EDITOR` when none was
 * given), resolve the output path by the inference rule, enforce the
 * build-from-scratch phase gate, generate — either one file or one per
 * parallel track plus a coordination master — validate the structure, and
 * optionally run a feasibility review.
 *
 * `--fix-format` and `--dry-run` short-circuit before any of that.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as os from 'os';
import * as path from 'path';
import {
  collisionCandidates,
  formatIterationMode,
  formatPlanEditorHint,
  generateMasterFile,
  parseIterationMode,
  processPlanTemplate,
  renderTemplate,
  stripCodeFences,
  validateMilestonesOutput,
  type RefinementDomain,
} from '@agent-harbor/workflow-sdk';
import {
  flagBool,
  flagList,
  flagNumber,
  flagOptional,
  flagString,
  getLedgerPath,
  goalOf,
  parseArgs,
  readAhLibAsset,
  readContextDir,
  renderWorkflowTemplate,
  runLoop,
  type ParsedArgs,
} from '../utils.js';
import {
  askOne,
  askOptionsFromFlags,
  defaultDeps,
  type AskOptions,
  type LoopDeps,
} from '../ask.js';
import { ledgerConverged } from '../gate.js';

/** Default target milestone count, matching `ah plan --milestones`. */
const DEFAULT_MILESTONES = 5;
/** Where the outer-agent prompt the dry-run renders comes from. */
const OUTER_AGENT_TEMPLATE = 'iterative-planning/outer-agent.md';
/** Substituted into the outer-agent prompt as `{{MILESTONES_SPEC_PATH}}`. */
const MILESTONES_SPEC_PATH = 'ah-lib/specs/Milestones-Files.md';

/** Serialise a path with forward slashes so prompts are host-identical. */
function toPosix(value: string): string {
  return value.split(path.sep).join('/');
}

/**
 * Open `$EDITOR` on a hint block and return what the user wrote.
 *
 * Saving an empty file aborts: an empty goal would otherwise produce a plan
 * for nothing in particular.
 */
function promptGoalViaEditor(
  output: string | undefined,
  iterationsRaw: string | undefined,
): string {
  const hint = formatPlanEditorHint(output, iterationsRaw);
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ah-plan-'));
  const file = path.join(dir, 'GOAL.md');
  fs.writeFileSync(file, `\n${hint}`, 'utf8');

  const editor = process.env.AH_EDITOR ?? process.env.VISUAL ?? process.env.EDITOR;
  if (!editor) {
    fs.rmSync(dir, { recursive: true, force: true });
    throw new Error(
      'No goal given and no $EDITOR set. Pass the goal as an argument, or set $EDITOR.',
    );
  }

  try {
    const result = spawnSync(editor, [file], { stdio: 'inherit', shell: true });
    if (result.status !== 0) {
      throw new Error(`$EDITOR exited ${result.status ?? 'abnormally'}`);
    }
    const goal = processPlanTemplate(fs.readFileSync(file, 'utf8'), hint).trim();
    if (goal.length === 0) {
      throw new Error('Aborted: empty goal.');
    }
    return goal;
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

/**
 * Resolve where the plan is written.
 *
 * An explicit `--output` wins outright. Otherwise the name is inferred from
 * the goal; an existing file is either backed up to `<name>.bak` under
 * `--force` or side-stepped with a `-2`, `-3`, … suffix, so a second plan
 * never silently overwrites the first.
 */
function resolveOutputPath(args: ParsedArgs, goal: string): string {
  const explicit = flagOptional(args, 'output');
  if (explicit) return path.resolve(explicit);

  // Same default as `ah plan --directory` (crates/ah-cli/src/plan.rs): plans
  // live in the repository's milestones/ directory.
  const directory = path.resolve(flagString(args, 'directory', 'milestones'));
  const force = flagBool(args, 'force');

  let first: string | undefined;
  for (const candidate of collisionCandidates(goal)) {
    const target = path.join(directory, candidate);
    if (first === undefined) {
      first = target;
      if (!fs.existsSync(target)) return target;
      if (force) {
        fs.renameSync(target, `${target}.bak`);
        return target;
      }
      continue;
    }
    if (!fs.existsSync(target)) return target;
  }
  throw new Error(`Could not find a free inferred output path under ${directory} (tried -2..-999)`);
}

/**
 * The build-from-scratch phase gate.
 *
 * `ah plan` is the entry into the planning phase, so a `--from-features`
 * catalog must have passed its completeness gate and a `--from-spec` suite its
 * convergence gate first. A directory that never ran a refinement campaign has
 * no ledger and is not gated.
 */
function enforcePlanGate(args: ParsedArgs): void {
  const unmet: string[] = [];

  const check = (dir: string | undefined, domain: RefinementDomain, describe: string) => {
    if (!dir) return;
    const resolved = path.resolve(dir);
    const projectName = path.basename(resolved);
    const ledgerPath = getLedgerPath(projectName, { outputDir: resolved, domain });
    if (!fs.existsSync(ledgerPath)) return;
    if (ledgerConverged(ledgerPath)) return;
    unmet.push(`${describe} (ledger ${ledgerPath})`);
  };

  check(
    flagOptional(args, 'from-features'),
    'research',
    `feature catalog ${flagOptional(args, 'from-features')} has not passed its completeness gate`,
  );
  check(
    flagOptional(args, 'from-spec'),
    'spec',
    `spec suite ${flagOptional(args, 'from-spec')} has not passed its convergence gate`,
  );

  if (unmet.length === 0) return;

  if (flagBool(args, 'skip-gate')) {
    for (const gate of unmet) {
      console.warn(`phase gate not met (continuing due to --skip-gate): ${gate}`);
    }
    return;
  }

  throw new Error(
    'ah plan refuses to enter the planning phase: the build-from-scratch gate has not been ' +
      `cleared.\n${unmet.map(g => `  - ${g}`).join('\n')}\n\n` +
      'Drive each phase to its gate first:\n' +
      '  ah research refine   # to the completeness gate\n' +
      '  ah spec refine       # to the convergence gate\n\n' +
      'Or pass --skip-gate to plan from not-yet-converged inputs.',
  );
}

/** Write generated milestone content, reporting any structural problems. */
function writePlan(target: string, content: string): void {
  const issues = validateMilestonesOutput(content);
  if (issues.length > 0) {
    // Reported, not rejected: a partial plan a human can repair beats
    // discarding a long generation run. `ah lint` gives the detail, and
    // `gatePlans` below refuses to report success on a plan the gate rejects.
    console.warn(`Generated plan has structural issues:\n  - ${issues.join('\n  - ')}`);
    console.warn('The file has been written but may need manual corrections.');
  }
  fs.mkdirSync(path.dirname(target), { recursive: true });
  fs.writeFileSync(target, stripCodeFences(content), 'utf8');
  console.log(`  Created: ${target}`);
}

/** Announced before the gate runs, so a reader can see it was reached. */
export const PLAN_GATE_LINE = 'Gating the generated plan through `ah milestone check`';

/**
 * Run the generated plan through `ah milestone check` — the same gate every
 * consumer of a plan runs — and fail the command if it refuses.
 *
 * This is the loop closed. `ah plan` used to validate its own output against a
 * six-substring probe of its own devising and report success; the plan then met
 * the real gate for the first time when a campaign tried to execute it, days
 * later, having already been read and approved by a human who had no reason to
 * doubt it. Every plan the pipeline produced was in fact refused by
 * `ah milestone check`, because the generation template never mentioned
 * `* Introduction` or `:last_updated:` and nothing in between compared the two.
 *
 * The file is written FIRST and stays on disk when the gate refuses. That is
 * deliberate and it is the same judgement `writePlan` makes: a generation run
 * is expensive, a rejected plan is repairable, and the operator needs to see
 * what was produced in order to repair it. What is NOT preserved is the false
 * report of success — the command exits non-zero and names the gate.
 *
 * `--no-gate` skips it, for the one case that is legitimate: generating a plan
 * in a tree where the `ah` binary on PATH is not the one being developed.
 */
async function gatePlans(targets: string[], args: ParsedArgs, deps: LoopDeps): Promise<void> {
  if (flagBool(args, 'no-gate')) {
    console.warn('Skipping `ah milestone check` on the generated plan (--no-gate).');
    return;
  }

  const refused: Array<{ target: string; reason: string }> = [];
  for (const target of targets) {
    console.log(`${PLAN_GATE_LINE}: ${target}`);
    try {
      const output = await deps.runAh(['milestone', 'check', target]);
      if (output.trim().length > 0) console.log(output.trimEnd());
    } catch (err) {
      refused.push({ target, reason: (err as Error).message });
    }
  }

  if (refused.length === 0) {
    console.log('Generated plan passes `ah milestone check`.');
    return;
  }

  throw new Error(
    'The generated plan does not pass `ah milestone check`, the gate every consumer of a ' +
      'plan runs before executing it:\n' +
      refused.map(({ target, reason }) => `  - ${target}: ${reason}`).join('\n') +
      '\n\nThe file has been written so it can be repaired — run `ah lint <file>` for the ' +
      'per-rule detail, or `ah plan --fix-format <file>` for a formatting-only pass. ' +
      'Pass --no-gate to generate without the gate.',
  );
}

/** `--fix-format`: repair org formatting without changing plan substance. */
async function runFixFormat(filePath: string, ask: AskOptions, deps: LoopDeps): Promise<void> {
  const target = path.resolve(filePath);
  if (!fs.existsSync(target)) {
    throw new Error(`Milestone file not found: ${target}`);
  }
  const original = fs.readFileSync(target, 'utf8');

  console.log(`Fixing formatting in: ${target}`);
  const result = await askOne(
    renderWorkflowTemplate('milestone-format-cleanup.md', {
      MILESTONE_FILE_CONTENT: original,
    }),
    'the formatting cleanup',
    ask,
    deps,
  );
  const cleaned = stripCodeFences(result.content);

  // A cleanup that changes the milestone count changed substance, which is
  // exactly what this mode promises not to do. Park it beside the original
  // rather than overwriting a plan with a lossy rewrite.
  const countMilestones = (text: string) => (text.match(/^\*\* M\d+:/gm) ?? []).length;
  if (countMilestones(original) !== countMilestones(cleaned)) {
    const parked = target.replace(/\.org$/, '.cleaned.org');
    fs.writeFileSync(parked, cleaned, 'utf8');
    console.warn(
      `Warning: cleanup changed milestone count (${countMilestones(original)} → ` +
        `${countMilestones(cleaned)}). Written to ${parked} instead.`,
    );
    return;
  }

  fs.writeFileSync(target, cleaned, 'utf8');
  console.log(`Fixed formatting in: ${target}`);
  const issues = validateMilestonesOutput(cleaned);
  if (issues.length > 0) {
    console.warn(`Structural issues remain:\n  - ${issues.join('\n  - ')}`);
  }
}

/** `--review`: a feasibility pass over the generated plan. */
async function runReview(
  outputPath: string,
  description: string,
  ask: AskOptions,
  deps: LoopDeps,
): Promise<void> {
  console.log('Reviewing plan for feasibility...');
  const planContent = fs.readFileSync(outputPath, 'utf8');
  const result = await askOne(
    renderWorkflowTemplate('milestone-plan-review.md', {
      PLAN_CONTENT: planContent,
      PROJECT_DESCRIPTION: description,
    }),
    'the feasibility review',
    ask,
    deps,
  );

  console.log('--- Plan Review ---');
  console.log(result.content);
  const reviewPath = outputPath.replace(/\.org$/, '.review.md');
  fs.writeFileSync(reviewPath, result.content, 'utf8');
  console.log(`Review saved to: ${reviewPath}`);
}

export async function executeLoop(deps: LoopDeps = defaultDeps, argv?: string[]): Promise<void> {
  const args = parseArgs(argv);

  const ask = askOptionsFromFlags(
    (name, fallback) => flagString(args, name, fallback),
    name => flagOptional(args, name),
    name => flagBool(args, name),
    name => flagList(args, name),
  );

  const fixFormat = flagOptional(args, 'fix-format');
  if (fixFormat) {
    await runFixFormat(fixFormat, ask, deps);
    return;
  }

  const iterationsRaw = flagOptional(args, 'iterations');
  const description =
    goalOf(args) || promptGoalViaEditor(flagOptional(args, 'output'), iterationsRaw);

  // `--dry-run`: resolve the path and iteration mode, render the outer-agent
  // prompt the live run would send, and exit without contacting a provider.
  if (flagBool(args, 'dry-run')) {
    const inferred = resolveOutputPath(args, description);
    const mode = parseIterationMode(iterationsRaw);
    const relatedSpecs = flagList(args, 'related-spec');

    const prompt = renderTemplate(readAhLibAsset('workflows', ...OUTER_AGENT_TEMPLATE.split('/')), {
      GOAL: description,
      OUTPUT_PATH: toPosix(inferred),
      ITERATIONS: iterationsRaw ?? 'auto',
      REPO_ROOT: process.cwd(),
      MILESTONES_SPEC_PATH,
      RELATED_SPECS: relatedSpecs.length > 0 ? relatedSpecs.map(toPosix).join(', ') : '(none)',
    });

    console.log('ah plan: dry-run (no review iterations dispatched, provider lookup skipped)');
    console.log(`  goal: ${description || '<none>'}`);
    console.log(`  inferred output path: ${inferred}`);
    console.log(`  iteration mode: ${formatIterationMode(mode)}`);
    console.log('');
    console.log('--- BEGIN PROMPT ---');
    console.log(prompt.endsWith('\n') ? prompt.trimEnd() : prompt);
    console.log('--- END PROMPT ---');
    return;
  }

  const fromSpec = flagOptional(args, 'from-spec');
  const fromFeatures = flagOptional(args, 'from-features');
  if (!description && !fromSpec && !fromFeatures) {
    throw new Error(
      'No project description or input sources provided.\n\nUsage:\n' +
        '  ah plan "Build me a clone of product P with features X, Y, Z"\n' +
        '  ah plan --from-spec specs/my-project/ "A task management application"\n' +
        '  ah plan --from-features specs/features/ --milestones 8 "My project"',
    );
  }

  enforcePlanGate(args);

  const milestoneCount = flagNumber(args, 'milestones', DEFAULT_MILESTONES);
  const outputPath = resolveOutputPath(args, description);
  const basePrompt = renderWorkflowTemplate('milestone-planning.md', {
    PROJECT_DESCRIPTION: description,
    FEATURE_CONTEXT: readContextDir(fromFeatures) || '(no feature catalog supplied)',
    SPEC_CONTEXT: readContextDir(fromSpec) || '(no specification suite supplied)',
    MILESTONE_COUNT: String(milestoneCount),
    // `:last_updated:` must be a real date in `YYYY-MM-DD` form or `ah lint`
    // rejects the file. A model has no reliable idea what today is, so it is
    // told rather than asked — the alternative is a generator that produces a
    // plausible date and a gate that refuses it.
    TODAY: new Date().toISOString().slice(0, 10),
  });

  if (!flagBool(args, 'parallel-tracks')) {
    console.log(`Planning ${milestoneCount} milestone(s) into ${outputPath}`);
    const result = await askOne(basePrompt, 'the milestone plan', ask, deps);
    console.log(`  Got response from ${result.provider}`);
    writePlan(outputPath, result.content);

    if (flagBool(args, 'review')) {
      await runReview(outputPath, description, ask, deps);
    }
    await gatePlans([outputPath], args, deps);
    console.log('Plan generation complete.');
    return;
  }

  // Parallel tracks: one plan per track plus a coordination master.
  const tracks = flagList(args, 'tracks');
  const trackNames = tracks.length > 0 ? tracks : ['backend', 'frontend', 'infrastructure'];
  const outputDir = path.dirname(outputPath);

  const succeeded: Array<{ track: string; filename: string }> = [];
  const failed: Array<{ track: string; reason: string }> = [];

  for (const [index, track] of trackNames.entries()) {
    console.log(`Generating track ${index + 1}/${trackNames.length}: ${track}...`);
    const prompt =
      `${basePrompt}\n\nFocus on the ${track} track — generate milestones only for ` +
      `${track}-related features.`;
    try {
      const result = await askOne(prompt, `the ${track} track plan`, ask, deps);
      const filename = `${track}.milestones.org`;
      writePlan(path.join(outputDir, filename), result.content);
      succeeded.push({ track, filename });
    } catch (err) {
      console.warn(`  Failed: ${(err as Error).message}`);
      failed.push({ track, reason: (err as Error).message });
    }
  }

  if (succeeded.length > 0) {
    const masterPath = path.join(outputDir, 'master.milestones.org');
    const today = new Date().toISOString().slice(0, 10);
    fs.writeFileSync(masterPath, generateMasterFile(succeeded, today), 'utf8');
    console.log(`  Created: ${masterPath}`);
  }

  // Every track plan goes through the same gate. The master file is a
  // coordination stub with no milestones of its own, so it is not gated.
  const trackPaths = succeeded.map(({ filename }) => path.join(outputDir, filename));

  if (failed.length === 0) {
    await gatePlans(trackPaths, args, deps);
    console.log(`Plan generation complete. ${succeeded.length} tracks generated successfully.`);
    return;
  }

  console.warn(
    `Plan generation complete. ${succeeded.length}/${trackNames.length} tracks succeeded.`,
  );
  for (const { track, reason } of failed) {
    console.warn(`  - ${track}: ${reason}`);
  }
  if (succeeded.length === 0) {
    throw new Error('All tracks failed to generate plans.');
  }
  await gatePlans(trackPaths, args, deps);
}

// Auto-run only as a script; importing it for a test must not start a campaign.
if (require.main === module) {
  runLoop('plan', () => executeLoop());
}
