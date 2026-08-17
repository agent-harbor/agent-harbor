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
import { deriveProjectName, ledgerDirForDomain } from '@agent-harbor/workflow-sdk';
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

/** Generate one document and write it, returning its content. */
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
  const outputDir = flagString(args, 'output-dir', 'specs');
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
    emitDryRunPrompt(promptFor(documents[0].template));
    return;
  }

  console.log(`Generating ${deep ? 'deep' : 'quick'} spec for: ${description}`);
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
    fs.writeFileSync(indexPath, generateSpecIndex(description, written), 'utf8');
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
  // The ledger root travels explicitly. `getLedgerPath` reads `--output-dir` as
  // the PROJECT directory and takes its parent, but what this loop forwards is
  // the projects-parent (`specs`), so re-deriving there would root the campaign
  // one level too high — at `<repo>/.spec-refinement/` rather than the
  // `specs/.spec-refinement/` that `ah spec refine` and `ah spec status` read.
  // A campaign that writes a ledger nobody later reads is worse than a verbose
  // handoff.
  // …and so does the campaign AGENT, when the caller named one. `ah spec new`
  // itself has no `--agent` (generation is an `ah ask` fan-out across
  // providers, not a session), but the `spec` workflow router does — it is a
  // top-level option forwarded for every action — so `ah exec spec new --deep
  // --agent codex` really does arrive here with a name. Dropping it left the
  // refinement campaign's supervisor on `agentic/spec-refine.js`'s own
  // `flagString(args, 'agent', 'claude')` fallback, which is the same defect
  // shape as `agentic/design.ts` and the fixed refinement loops: an agent named
  // in the invocation but not in the request. Absent stays absent, so an
  // unnamed agent still means the campaign's own default rather than `""`.
  const campaignAgent = flagString(args, 'agent', '').trim();
  emitRunScript('ah-lib/dist/loops/agentic/spec-refine.js', [
    `--project-name=${projectName}`,
    `--output-dir=${outputDir}`,
    `--ledger-root=${path.resolve(outputDir, ledgerDirForDomain('spec'))}`,
    ...(campaignAgent ? [`--agent=${campaignAgent}`] : []),
    '--until-converged',
  ]);
}

// Auto-run only as a script; importing it for a test must not generate a suite.
if (require.main === module) {
  runLoop('spec-new', () => executeLoop());
}
