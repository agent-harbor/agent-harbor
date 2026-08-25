/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah spec new` — the specification generation pipeline.
 *
 * Generation is a rigid pipeline (`Spec-Writing.md` §"Execution model"):
 * resolve the document set, generate each document from its template by
 * fanning out across providers and taking the best answer, and write it.
 *
 * `--quick` stops there — it "skips refinement entirely". `--deep` chains
 * straight into `ah spec refine --until-converged`; that handoff, not the
 * document count, is the real difference between the two modes.
 *
 * The provider fan-out is `ah ask`; everything else — which documents, from
 * which template, written where — is here in ah-lib where it can be changed.
 */

import * as fs from 'fs';
import * as path from 'path';
import {
  assertGeneratedSpec,
  deriveProjectName,
  ledgerDirForDomain,
  validateGeneratedSpec,
  formatConformanceIssues,
} from '@agent-harbor/workflow-sdk';
import {
  emitDryRunPrompt,
  emitRunScript,
  flagBool,
  flagList,
  flagOptional,
  flagString,
  goalOf,
  parseArgs,
  readContextDir,
  renderWorkflowTemplate,
  runLoop,
} from '../utils.js';
import {
  askOne,
  askOptionsFromFlags,
  defaultDeps,
  type AskOptions,
  type LoopDeps,
} from '../ask.js';
import {
  AUTHORITATIVE_REQUIREMENTS_FILE,
  emitAuthoritativeRequirements,
} from '../authoritative.js';

/**
 * The deep-mode document set: the file each document is written to, and the
 * ah-lib template it is generated from.
 */
const DEEP_DOCUMENTS: Array<{ file: string; template: string; description: string }> = [
  { file: 'PRD.md', template: 'spec-prd.md', description: 'Product Requirements Document' },
  {
    file: 'Architecture.md',
    template: 'spec-architecture.md',
    description: 'System architecture and design decisions',
  },
  { file: 'API.md', template: 'spec-api.md', description: 'API contracts and endpoints' },
];

/**
 * The line that states which agent the refinement campaign will run as.
 *
 * Printed rather than merely resolved, because the resolution has two inputs
 * and a reader of the run must be able to tell which one answered. A campaign
 * that silently picked its own agent is the defect M22 exists for; a campaign
 * that picked the right one and said nothing is the same run with the evidence
 * removed.
 */
export const CAMPAIGN_AGENT_LINE = 'Refinement campaign agent:';

/**
 * Which agent the `--deep` refinement campaign runs as.
 *
 * `ah spec new` has no agent of its OWN — generation is an `ah ask` fan-out
 * across providers, not a session — but the campaign it hands off to is a
 * supervising agent session, so the hand-off must carry a name. There are
 * exactly two places an invocation can have said one, and both are read:
 *
 * 1. `--agent <name>`. The `spec` workflow router forwards it for every action
 *    (`ah-lib/workflows/spec.ts`), so `ah spec new --deep --agent codex` really
 *    does arrive here with a name.
 * 2. `--only-agents --include <one agent>`. Under `--only-agents` the include
 *    list is the set of LOCAL AGENTS the run may use, so a list of exactly one
 *    is the operator naming that agent — and handing the campaign a different
 *    one would send traffic to an agent the invocation excluded. This is a
 *    reading of what the caller said, not a default: it applies only when the
 *    answer is unambiguous, and it is announced.
 *
 * Anything else REFUSES. That is the point of the milestone: this hand-off used
 * to omit `--agent` whenever the invocation had not spelled one, and
 * `agentic/spec-refine.ts` answered the omission with a hardcoded `claude`. So
 * `ah spec new --deep --only-agents --include codex` generated its suite with
 * codex and then refined it with Claude — for four of the five matrix agents at
 * once, and invisibly for the fifth.
 *
 * The refusal happens BEFORE any document is generated. A campaign that cannot
 * be started should cost one line, not a full generation pass first.
 */
export function resolveCampaignAgent(args: ReturnType<typeof parseArgs>): string {
  const named = flagString(args, 'agent', '').trim();
  if (named) return named;

  if (flagBool(args, 'only-agents')) {
    const included = flagList(args, 'include')
      .map(name => name.trim())
      .filter(name => name.length > 0);
    if (included.length === 1) return included[0];
  }

  throw new Error(
    '`ah spec new --deep` hands off to a refinement campaign, and the campaign ' +
      'runs as an agent this invocation never named.\n\n' +
      'Name one with `--agent <name>` (e.g. `ah spec new --deep --agent codex …`), ' +
      'or restrict the run to a single local agent with `--only-agents --include <name>`.\n\n' +
      'This is refused rather than defaulted on purpose: the hand-off used to omit ' +
      'the name and let the campaign choose Claude for itself, so a run the operator ' +
      'had pinned to one agent was refined by another and nothing said so.',
  );
}

/** Render the suite's index from the documents that were actually written. */
function generateSpecIndex(
  description: string,
  documents: Array<{ file: string; description: string }>,
): string {
  return [
    '# Spec Index',
    '',
    `Auto-generated specification suite for: ${description}`,
    '',
    '## Documents',
    '',
    '| Document | Description |',
    '|----------|-------------|',
    ...documents.map(doc => `| [${doc.file}](${doc.file}) | ${doc.description} |`),
    '',
  ].join('\n');
}

/** The suffix a refused document is parked under, beside where it would have gone. */
export const REJECTED_SUFFIX = '.rejected';

/**
 * Generate one document, check it conforms, and write it.
 *
 * The conformance check happens BEFORE the write, and that ordering is the
 * whole point. `generateDocument` used to write `result.content` verbatim with
 * zero structural checks of any kind, so a provider refusal, a truncated
 * stream, an answer that echoed the prompt back, or a whole document wrapped in
 * a code fence all landed on disk as `PRD.md` — and the first thing that
 * noticed was whoever read it next, or the refinement campaign that spent a
 * round trying to review a file containing the word "Sorry".
 *
 * A refused document is parked at `<file>.rejected` rather than discarded. The
 * evidence is what an operator needs to decide whether to re-run or reword, and
 * a failure that leaves nothing behind teaches nobody anything. What must not
 * happen is that it lands under the name the rest of the suite refers to.
 */
async function generateDocument(
  file: string,
  prompt: string,
  projectDir: string,
  ask: AskOptions,
  deps: LoopDeps,
): Promise<string> {
  console.log(`\nGenerating ${file}...`);
  const result = await askOne(prompt, file, ask, deps);
  console.log(`  Got response from ${result.provider}${result.model ? ` (${result.model})` : ''}`);

  const target = path.join(projectDir, file);
  fs.mkdirSync(path.dirname(target), { recursive: true });

  const issues = validateGeneratedSpec(file, result.content);
  const warnings = issues.filter(issue => issue.severity === 'warning');
  if (issues.some(issue => issue.severity === 'error')) {
    const parked = `${target}${REJECTED_SUFFIX}`;
    fs.writeFileSync(parked, result.content, 'utf8');
    console.error(`  REFUSED: ${file} does not conform; the answer is parked at ${parked}`);
    assertGeneratedSpec(file, result.content);
  }
  if (warnings.length > 0) {
    console.warn(`  ${file} conforms, with notes:\n${formatConformanceIssues(warnings)}`);
  }

  fs.writeFileSync(target, result.content, 'utf8');
  console.log(`  Created: ${target}`);
  return result.content;
}

export async function executeLoop(deps: LoopDeps = defaultDeps, argv?: string[]): Promise<void> {
  const args = parseArgs(argv);

  const description = goalOf(args);
  if (!description) {
    throw new Error(
      'No project description provided.\n\nUsage:\n' +
        '  ah spec "Build me a clone of product P with features X, Y, Z"\n' +
        '  ah spec --deep --project-name my-app "A task management application"',
    );
  }

  const projectName = flagString(args, 'project-name', deriveProjectName(description));
  // `specs/Public/<Project>/`, the layout `specs/Public/CLI.md`,
  // `ah-lib/specs/Feature-Catalog.md` and `ah plan`'s own `--directory` default
  // all describe. It used to be `specs/`, so three specs described a layout no
  // command produced; M2 and M3 both recorded the gap and neither closed it
  // because the two halves are one decision. This is that decision, applied to
  // `ah research` in the same change.
  const outputDir = flagString(args, 'output-dir', path.join('specs', 'Public'));
  const projectDir = path.resolve(outputDir, projectName);
  const featuresDir = flagOptional(args, 'from-features');
  const featureContext = readContextDir(featuresDir, { extensions: ['.org', '.md'] });
  const deep = flagBool(args, 'deep');

  const ask = askOptionsFromFlags(
    (name, fallback) => flagString(args, name, fallback),
    name => flagOptional(args, name),
    name => flagBool(args, name),
    name => flagList(args, name),
  );

  // Resolved BEFORE generation, and before the dry-run preview, so an
  // invocation that cannot name its campaign agent fails in a line rather than
  // after three document-generating fan-outs.
  const campaignAgent = deep ? resolveCampaignAgent(args) : undefined;

  const documents = deep
    ? DEEP_DOCUMENTS
    : [
        {
          file: 'Spec.md',
          template: 'spec-generation.md',
          description: 'Combined specification',
        },
      ];

  const promptFor = (template: string) =>
    renderWorkflowTemplate(template, {
      PROJECT_DESCRIPTION: description,
      FEATURE_CONTEXT: featureContext || '(no feature catalog supplied)',
    });

  if (flagBool(args, 'dry-run')) {
    console.log('Outer loop mode: rigid');
    console.log(`Mode: ${deep ? 'deep' : 'quick'}`);
    console.log(`Project: ${projectName}`);
    console.log(`Output: ${projectDir}`);
    console.log(`Documents: ${documents.map(d => d.file).join(', ')}`);
    if (campaignAgent) console.log(`${CAMPAIGN_AGENT_LINE} ${campaignAgent}`);
    emitDryRunPrompt(promptFor(documents[0].template));
    return;
  }

  console.log(`Generating ${deep ? 'deep' : 'quick'} spec for: ${description}`);
  if (campaignAgent) console.log(`${CAMPAIGN_AGENT_LINE} ${campaignAgent}`);
  fs.mkdirSync(projectDir, { recursive: true });

  // The Tier-1 authoritative-requirements document is part of every mode's
  // core suite, and is emitted BEFORE generation so the developer's binding
  // intent exists even if a later document fails.
  emitAuthoritativeRequirements(projectDir, description, featuresDir);

  const written: Array<{ file: string; description: string }> = [];
  for (const doc of documents) {
    await generateDocument(doc.file, promptFor(doc.template), projectDir, ask, deps);
    written.push({ file: doc.file, description: doc.description });
  }

  if (deep) {
    const indexPath = path.join(projectDir, 'Spec-Index.md');
    // The index lists EVERY document in the suite, and the Tier-1 document is
    // the one that most needs finding: it is the binding half, written first
    // and referenced by every review. It used to be omitted, because the index
    // was fed only the generated set — an index that under-reported the suite
    // by exactly the document a reader is most likely to be looking for. The
    // loop's own completion line already counted it (`written.length + 1`),
    // which is how the M24 audit spotted the disagreement.
    const suite = [
      {
        file: AUTHORITATIVE_REQUIREMENTS_FILE,
        description: 'Tier-1 authoritative requirements (binding; the developer stated these)',
      },
      ...written,
    ];
    fs.writeFileSync(indexPath, generateSpecIndex(description, suite), 'utf8');
    console.log(`  Created: ${indexPath}`);
  }

  // A generation failure must not leave the suite without its binding half.
  const authoritativePath = path.join(projectDir, AUTHORITATIVE_REQUIREMENTS_FILE);
  if (!fs.existsSync(authoritativePath)) {
    emitAuthoritativeRequirements(projectDir, description, featuresDir);
  }

  if (!deep) {
    console.log(`\nSpec generation complete. Output: ${projectDir}`);
    return;
  }

  console.log(
    `\nSpec generation complete. ${written.length + 1} documents written to ${projectDir}`,
  );
  // What makes `--deep` deep is not the document count — it is that generation
  // is followed by refinement to the convergence gate. The handoff is emitted
  // here, in the mode that owns the decision, so the campaign addresses the
  // directory this run actually wrote rather than a project name re-derived by
  // a second caller from the same description.
  console.log('Generation complete; handing off to the refinement campaign.');
  // Resolved above for every `--deep` run, and this branch is only reachable
  // when `deep` is true — so this narrows the type rather than deciding
  // anything. It still THROWS rather than forwarding `--agent=`: an empty name
  // is an unknown name, and the whole point of the milestone is that the
  // campaign must never start without one.
  if (!campaignAgent) {
    throw new Error(
      'internal: a deep run reached the refinement handoff without a campaign agent',
    );
  }
  // The ledger root travels explicitly. `getLedgerPath` reads `--output-dir` as
  // the PROJECT directory and takes its parent, but what this loop forwards is
  // the projects-parent (`specs`), so re-deriving there would root the campaign
  // one level too high — at `<repo>/.spec-refinement/` rather than the
  // `specs/.spec-refinement/` that `ah spec refine` and `ah spec status` read.
  // A campaign that writes a ledger nobody later reads is worse than a verbose
  // handoff.
  //
  // …and so does the campaign AGENT, resolved above from what the invocation
  // actually named. It is ALWAYS forwarded now: an omitted `--agent` is what
  // let the campaign fall through to a default nobody chose, and the resolution
  // that produced this name is announced on stdout rather than inferred by the
  // reader.
  emitRunScript('ah-lib/dist/loops/agentic/spec-refine.js', [
    `--project-name=${projectName}`,
    `--output-dir=${outputDir}`,
    `--ledger-root=${path.resolve(outputDir, ledgerDirForDomain('spec'))}`,
    `--agent=${campaignAgent}`,
    '--until-converged',
  ]);
}

// Auto-run only as a script; importing it for a test must not generate a suite.
if (require.main === module) {
  runLoop('spec-new', () => executeLoop());
}
