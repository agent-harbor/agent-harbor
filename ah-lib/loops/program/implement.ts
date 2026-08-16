/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The program implementation loop — Axis A `program`: "the Manager, given the
 * SDK + examples, *authors* a deterministic loop program that then runs — the
 * Transparent-Mode / prompt-recognition mode"
 * (`specs/Public/Adaptive-Execution-Loops.milestones.org` line 21), and its M5
 * deliverables.
 *
 * Two steps, and the seam between them is the point:
 *
 * 1. **Author.** One agent session is given the campaign, the `ah` command
 *    surface, the SDK's HTTP shape and the `smart` loop as a worked example, and
 *    writes a self-contained Node program to `.ah/task-loop.mjs`. The artifact is
 *    persisted rather than piped, so a human can read what the Manager wrote
 *    before it runs — M5's "inspectable artifact" deliverable.
 * 2. **Run.** The authored program is handed back to the workflow engine with
 *    `@run-script`, which runs it under the SAME environment every other loop
 *    script gets: the task-scoped `AH_SDK_TOKEN`, `AH_SDK_BASE_URL`, `AH_TASK_ID`
 *    and `AH_BIN`. That is why the program needs no package resolution and no
 *    credential of its own, and why its output flows through the engine's
 *    directive stream like any other loop's.
 *
 * An existing `.ah/task-loop.mjs` is REUSED rather than overwritten. Re-authoring
 * on every invocation would throw away an operator's edits to the very artifact
 * this mode exists to expose, and would make two runs of the same command
 * different programs. Delete the file to author a fresh one.
 *
 * **Reuse is not unconditional, because the thing being reused executes.** The
 * artifact is an ordinary file in the workspace: a previous campaign's program,
 * a program committed to the repository by whoever wrote the repository, or
 * anything else with write access to `.ah/` will sit at exactly that path, and
 * running it hands it this run's live task-scoped credential. So the loop writes
 * a provenance record beside the artifact when it authors one
 * (`.ah/task-loop.provenance.json`: the campaign it was authored for and the
 * digest it was authored with), and on a later run it will only reuse an
 * artifact silently when that record exists and names THIS campaign. An artifact
 * with no record, or one authored for a different plan or a different milestone
 * selection, is refused until the operator says `--allow-unverified-program` —
 * which keeps "I wrote this program by hand" working while making "the
 * repository shipped one" a decision somebody took rather than a default.
 *
 * Whatever ends up running is printed first, indented, so the run's own log is a
 * record of the exact program that executed. The indent is not cosmetic: the
 * engine reads a loop's stdout for `@`-prefixed directives, so an unindented
 * echo of a program containing such a line would be a directive-injection seam.
 */

import * as fs from 'fs';
import * as path from 'path';
import { driverPromptFor, implementContextFromArgs, renderDryRun } from '../milestone-execution.js';
import { guidanceSection } from '../refinement.js';
import {
  ahLibPath,
  emitDryRunPrompt,
  emitRunScript,
  flagBool,
  parseArgs,
  renderWorkflowTemplate,
  runLoop,
  runSession,
} from '../utils.js';
import {
  campaignFingerprint,
  echoProgram,
  hasBeenEdited,
  readProvenance,
  reuseObjection,
  writeProvenance,
} from './artifact.js';

/** Where the authored program is persisted, relative to the workspace. */
const ARTIFACT = path.join('.ah', 'task-loop.mjs');

/** Where the loop records what it authored, and for which campaign. */
const PROVENANCE = path.join('.ah', 'task-loop.provenance.json');

/** The reference implementation handed to the authoring Manager. */
const REFERENCE_LOOP = ['loops', 'smart', 'implement.ts'];

/** Stands in for the reference source while the template is validated. */
const REFERENCE_SENTINEL = '@@SMART_LOOP_REFERENCE@@';

function readReferenceLoop(): string {
  const candidate = ahLibPath(...REFERENCE_LOOP);
  if (fs.existsSync(candidate)) return fs.readFileSync(candidate, 'utf8');
  // A packaged ah-lib that ships only its assets still authors a program; it
  // just does so without the worked example. Saying so beats a silent gap that
  // the Manager reads as "there is no reference".
  return '// (the smart loop source is not available in this ah-lib layout)';
}

async function executeLoop(): Promise<void> {
  const args = parseArgs();
  const ctx = await implementContextFromArgs(args);
  ctx.loopMode = 'program';

  if (ctx.selected.length === 0) {
    console.log('No pending milestones to implement.');
    return;
  }

  const artifact = path.resolve(ARTIFACT);
  const provenancePath = path.resolve(PROVENANCE);
  const campaign = campaignFingerprint(
    ctx.file,
    ctx.selected.map(m => m.id),
  );
  // The reference loop is TypeScript, so it is full of `${…}` template literals
  // that the placeholder machinery would either substitute or — more likely —
  // report as unresolved, failing the render over the example's own source. It
  // is spliced in AFTER the template is rendered and checked, so the check still
  // covers every placeholder the asset actually declares.
  const authoringPrompt = renderWorkflowTemplate('milestone-execution/program-authoring.md', {
    MILESTONE_FILE: ctx.file,
    MILESTONE_IDS: ctx.selected.map(m => m.id).join(', '),
    AGENT: ctx.agent,
    MAX_ITERATIONS: String(ctx.maxIterations),
    OUTPUT_PATH: artifact.split(path.sep).join('/'),
    GUIDANCE: guidanceSection(ctx.guidance),
    SMART_LOOP_REFERENCE: REFERENCE_SENTINEL,
  }).replace(REFERENCE_SENTINEL, readReferenceLoop());

  if (flagBool(args, 'dry-run')) {
    // The driver prompt for this mode is the AUTHORING prompt — that is the one
    // an operator tuning `program` needs to see. The implementation prompt the
    // authored program will send is shown too, because a program that does not
    // send it is a program that changed the campaign.
    renderDryRun(ctx, authoringPrompt, 'PROGRAM AUTHORING PROMPT');
    console.log(`Authored program artifact: ${artifact}`);
    // If one is already sitting there, the preview has to show THAT, because
    // that is what a real run would execute. A `--dry-run` that showed only the
    // prompt for a program it was never going to write is a preview of the wrong
    // thing — and this is the path on which an operator gets to read the program
    // before it is ever handed a credential.
    if (fs.existsSync(artifact)) {
      const existing = fs.readFileSync(artifact, 'utf8');
      const objection = reuseObjection(readProvenance(provenancePath), campaign);
      console.log(
        objection
          ? `An artifact is already present, and a real run would REFUSE it: ${objection}.`
          : 'An artifact is already present and a real run would reuse it.',
      );
      echoProgram(existing);
    } else {
      console.log('(none present; a real run would have the Manager author one)');
    }
    console.log('Implementation prompt the authored program is expected to send:');
    emitDryRunPrompt(driverPromptFor(ctx), 'IMPLEMENTATION DRIVER PROMPT');
    return;
  }

  if (fs.existsSync(artifact)) {
    const source = fs.readFileSync(artifact, 'utf8');
    const provenance = readProvenance(provenancePath);
    const objection = reuseObjection(provenance, campaign);

    if (objection && !flagBool(args, 'allow-unverified-program')) {
      throw new Error(
        `refusing to run the loop program at ${artifact}: ${objection}. ` +
          "Running it would hand this run's task-scoped credential to a program this " +
          'campaign did not author. Read it, then either delete it so the Manager ' +
          'authors a fresh one, or re-run with `--allow-unverified-program` to accept ' +
          'it deliberately.',
      );
    }

    if (objection) {
      console.warn(
        `!! running an UNVERIFIED loop program (${objection}); ` +
          'accepted via --allow-unverified-program',
      );
    } else if (hasBeenEdited(provenance, source)) {
      // The hand-edit case, which is the one this mode exists to support. It is
      // reused without ceremony; it is only reported, so the log says that the
      // program that ran is not the program that was authored.
      console.log(
        'The authored program has been edited since it was written; running the edited one.',
      );
    } else {
      console.log(`Reusing the authored loop program at ${artifact}`);
      console.log('(delete it to have the Manager author a fresh one)');
    }
    echoProgram(source);
  } else {
    console.log(`Authoring a loop program for ${ctx.selected.length} milestone(s)`);
    fs.mkdirSync(path.dirname(artifact), { recursive: true });
    await runSession('author the loop program', {
      // `supervisor` is the Manager's role in the SDK's session taxonomy — the
      // one whose entries `appendMilestoneEntry` treats as authoritative. The
      // authoring turn decides how the campaign is run, so it is that role and
      // not `planning`.
      role: 'supervisor',
      agent: ctx.agent,
      prompt: authoringPrompt,
      metadata: { phase: 'program-authoring', milestones: ctx.selected.map(m => m.id).join(',') },
    });

    if (!fs.existsSync(artifact)) {
      throw new Error(
        `the authoring session did not write ${artifact}; nothing to run. ` +
          'Re-run to try again, or write the program by hand and pass ' +
          '`--allow-unverified-program`.',
      );
    }
    // Record what was authored and for which campaign, BEFORE it runs. This is
    // the only thing that later distinguishes "the Manager wrote this for this
    // plan" from "a file of unknown origin is sitting at this path".
    const authored = fs.readFileSync(artifact, 'utf8');
    writeProvenance(provenancePath, campaign, authored);
    console.log(`Authored loop persisted to: ${artifact}`);
    echoProgram(authored);
  }

  // Hand the authored program back to the engine rather than spawning it here.
  // The engine runs it with the task-scoped SDK credential, the ah-lib roots and
  // `AH_BIN` already exported, and interprets its directives — so an authored
  // program is a first-class loop script rather than an orphan subprocess.
  emitRunScript(artifact, [
    `--file=${ctx.file}`,
    `--milestones=${ctx.selected.map(m => m.id).join(',')}`,
  ]);
}

runLoop('program implement loop', executeLoop);
