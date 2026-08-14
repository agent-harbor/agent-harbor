/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * `ah research` — feature discovery for a new project.
 *
 * Discovery is explicitly iterative: the first pass goes for breadth from
 * `feature-discovery.md`, and each later pass runs
 * `feature-discovery-expand.md` against the catalog written so far to fill
 * gaps. A pass that finds nothing new halts the loop rather than burning the
 * remaining budget.
 *
 * The catalog is rewritten after every pass so a run interrupted halfway still
 * leaves a usable catalog on disk, and the Tier-1 authoritative-requirements
 * document is emitted at the end from the developer-origin features.
 */

import * as fs from 'fs';
import * as path from 'path';
import {
  authoritativeProposals,
  developerFeatures,
  featureFilename,
  featureToOrg,
  generateFeatureIndex,
  mergeFeatures,
  parseFeatures,
  type Feature,
} from '@agent-harbor/workflow-sdk';
import {
  emitDryRunPrompt,
  flagBool,
  flagList,
  flagNumber,
  flagOptional,
  flagString,
  goalOf,
  parseArgs,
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
import { specRootForFeaturesDir, writeAuthoritativeRequirements } from '../authoritative.js';

/** Discovery passes when `--iterations` is not given. */
const DEFAULT_ITERATIONS = 2;

/** A compact summary of the catalog so far, for the expansion prompt. */
function existingFeaturesSummary(features: Feature[]): string {
  if (features.length === 0) return '(the catalog is still empty)';
  return features
    .map(
      feature =>
        `- ${feature.name} [${feature.priority}, ${feature.complexity}]` +
        (feature.dependsOn.length > 0 ? ` depends on: ${feature.dependsOn.join(', ')}` : ''),
    )
    .join('\n');
}

/** Write the whole catalog and its index. */
function writeCatalog(outputDir: string, description: string, features: Feature[]): void {
  fs.mkdirSync(outputDir, { recursive: true });
  for (const feature of features) {
    fs.writeFileSync(path.join(outputDir, featureFilename(feature)), featureToOrg(feature), 'utf8');
  }
  fs.writeFileSync(
    path.join(outputDir, 'Feature-Index.org'),
    generateFeatureIndex(description, features),
    'utf8',
  );
}

/** Prepend `--attach-bundle` context to the discovery prompt. */
async function withAttachedBundles(
  prompt: string,
  bundles: string[],
  deps: LoopDeps,
): Promise<string> {
  if (bundles.length === 0) return prompt;
  const sections: string[] = [];
  for (const name of bundles) {
    sections.push(await deps.runAh(['bundle', name, '--stdout']));
  }
  sections.push(prompt);
  return sections.join('\n\n---\n\n');
}

export async function executeLoop(deps: LoopDeps = defaultDeps, argv?: string[]): Promise<void> {
  const args = parseArgs(argv);

  const description = goalOf(args);
  if (!description) {
    throw new Error(
      'No project description provided.\n\nUsage:\n' +
        '  ah research "Build me a clone of product P with features X, Y, Z"\n' +
        '  ah research --project-name my-app "A task management application"',
    );
  }

  const outputDir = path.resolve(flagString(args, 'output-dir', path.join('specs', 'features')));
  const iterations = Math.max(1, flagNumber(args, 'iterations', DEFAULT_ITERATIONS));
  // `--no-auto-halt` keeps every requested pass running even once a pass stops
  // finding anything new.
  const autoHalt = !flagBool(args, 'no-auto-halt');

  const ask: AskOptions = askOptionsFromFlags(
    (name, fallback) => flagString(args, name, fallback),
    name => flagOptional(args, name),
    name => flagBool(args, name),
    name => flagList(args, name),
  );

  const firstPass = await withAttachedBundles(
    renderWorkflowTemplate('feature-discovery.md', {
      PROJECT_DESCRIPTION: description,
      OUTPUT_DIR: outputDir,
    }),
    flagList(args, 'attach-bundle'),
    deps,
  );

  if (flagBool(args, 'dry-run')) {
    console.log('Outer loop mode: rigid');
    console.log(`Output directory: ${outputDir}`);
    console.log(`Iterations: ${iterations}${autoHalt ? ' (auto-halt on)' : ''}`);
    emitDryRunPrompt(firstPass);
    return;
  }

  let features: Feature[] = [];

  for (let pass = 1; pass <= iterations; pass++) {
    const label = pass === 1 ? 'Initial discovery' : 'Expanding catalog';
    console.log(`\nPass ${pass}/${iterations}: ${label}`);

    const prompt =
      pass === 1
        ? firstPass
        : renderWorkflowTemplate('feature-discovery-expand.md', {
            PROJECT_DESCRIPTION: description,
            OUTPUT_DIR: outputDir,
            EXISTING_FEATURES: existingFeaturesSummary(features),
          });

    let discovered: Feature[];
    try {
      const result = await askOne(prompt, `the feature catalog (pass ${pass})`, ask, deps);
      console.log(`Got response from ${result.provider}`);
      discovered = parseFeatures(result.content);
    } catch (err) {
      // The bootstrap pass failing is fatal — there is no catalog to keep.
      // A later pass failing is not: the catalog written so far still stands.
      if (pass === 1) throw err;
      console.warn(`Warning: expansion pass ${pass} failed, stopping iterations.`);
      console.warn(`  ${(err as Error).message}`);
      break;
    }

    const before = features.length;
    features = mergeFeatures(features, discovered);
    const added = features.length - before;
    console.log(`  ${added} new feature(s); ${features.length} total`);

    // Written after every pass, so an interrupted run still leaves a catalog.
    writeCatalog(outputDir, description, features);

    if (pass > 1 && added === 0 && autoHalt) {
      console.log('  No new features found — halting early.');
      break;
    }
  }

  // The Tier-1 document is populated from the developer's description and the
  // developer-origin features, NOT from agent inference; agent proposals are
  // listed separately as unconfirmed.
  const specRoot = specRootForFeaturesDir(outputDir);
  const developer = developerFeatures(features).map(f => ({
    basename: featureFilename(f).replace(/\.org$/, ''),
    title: f.name,
    description: f.description,
  }));
  const proposals = authoritativeProposals(features).map(f => ({
    basename: featureFilename(f).replace(/\.org$/, ''),
    title: f.name,
    description: f.description,
  }));
  const arPath = writeAuthoritativeRequirements(specRoot, description, developer, proposals);
  console.log(
    `  Wrote ${arPath} (${developer.length} developer-authoritative feature(s), ` +
      `${proposals.length} agent proposal(s))`,
  );

  console.log(`\nFeature discovery complete: ${features.length} features in ${outputDir}`);
}

// Auto-run only as a script; importing it for a test must not start discovery.
if (require.main === module) {
  runLoop('research', () => executeLoop());
}
