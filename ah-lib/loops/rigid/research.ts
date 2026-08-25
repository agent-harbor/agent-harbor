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
 * Discovery is also explicitly WIDE, and that is the harder half. Every pass
 * fans out to every configured provider and keeps EVERY answer. It used to call
 * `askOne`, which returns the first non-empty result and discards the rest — so
 * a four-provider sweep cost four providers and yielded one opinion. That is
 * redundancy, which is the right strategy for GENERATING a document (one good
 * draft is the deliverable, the rest are insurance) and the wrong one for
 * DISCOVERY, where each provider is blind to what the others surface and the
 * blind spots are the reason to ask more than one.
 *
 * So the answers are consolidated instead: the union of everything found,
 * attributed per feature, with contested fields recorded as disagreements and
 * every provider that failed named as an absence. The cost is then honest — N
 * providers asked, N answers used, and a 3-of-4 sweep that says so.
 *
 * The catalog is rewritten after every pass so a run interrupted halfway still
 * leaves a usable catalog on disk, and the Tier-1 authoritative-requirements
 * document is emitted at the end from the developer-origin features.
 */

import * as fs from 'fs';
import * as path from 'path';
import {
  assertFeatureCatalog,
  authoritativeProposals,
  conformanceErrors,
  consolidateSweep,
  deriveProjectName,
  developerFeatures,
  featureFilename,
  featuresFromValue,
  featureToOrg,
  FEATURE_CATALOG_SCHEMA,
  FEATURE_INDEX_FILE,
  formatConformanceIssues,
  generateFeatureIndex,
  parseFeatures,
  validateFeatureCatalog,
  type CatalogFile,
  type Feature,
  type ProviderAbsence,
  type ProviderFindings,
  type SweepConsolidation,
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
  askOptionsFromFlags,
  defaultDeps,
  type AskOptions,
  type LoopDeps,
  type ProviderResult,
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

/**
 * Write the whole catalog, its index, and the sweep record behind them.
 *
 * Returns the catalog as it was written, so the caller can hold it to
 * `ah-lib/specs/Feature-Catalog.md` without reading it back off disk.
 */
function writeCatalog(
  outputDir: string,
  description: string,
  consolidated: SweepConsolidation,
): CatalogFile[] {
  fs.mkdirSync(outputDir, { recursive: true });
  const written: CatalogFile[] = [];
  for (const feature of consolidated.features) {
    const name = featureFilename(feature);
    const content = featureToOrg(feature);
    fs.writeFileSync(path.join(outputDir, name), content, 'utf8');
    written.push({ name, content });
  }
  const { features, ...sweep } = consolidated;
  const index = generateFeatureIndex(description, features, sweep);
  fs.writeFileSync(path.join(outputDir, FEATURE_INDEX_FILE), index, 'utf8');
  written.push({ name: FEATURE_INDEX_FILE, content: index });
  return written;
}

/**
 * What ONE provider contributed to a pass — features, or a stated reason there
 * are none.
 *
 * Every way of contributing nothing lands in the same place: an error from the
 * server, an empty body, an answer no parser could read. That uniformity is the
 * point. Each of them used to be handled somewhere else (or nowhere), and the
 * ones handled nowhere were the silent drops this loop existed to stop.
 */
type ProviderOutcome =
  | { readonly kind: 'features'; readonly provider: string; readonly features: Feature[] }
  | { readonly kind: 'absent'; readonly provider: string; readonly reason: string };

function readProvider(result: ProviderResult): ProviderOutcome {
  const provider = result.provider || 'unnamed provider';
  if (result.error) return { kind: 'absent', provider, reason: result.error };

  // A schema'd ask hands back an already-validated value. Reading it beats
  // re-scanning the prose for brackets: same data, one fewer parser.
  if (result.value !== undefined && result.value !== null) {
    try {
      return { kind: 'features', provider, features: featuresFromValue(result.value) };
    } catch (err) {
      return { kind: 'absent', provider, reason: (err as Error).message };
    }
  }

  if (typeof result.content !== 'string' || result.content.trim() === '') {
    return { kind: 'absent', provider, reason: 'empty response' };
  }
  try {
    return { kind: 'features', provider, features: parseFeatures(result.content) };
  } catch (err) {
    // An unreadable answer is an ABSENCE, not a fatal error. One provider
    // answering in prose must not take down the three that answered in JSON —
    // which is what a throw here used to do.
    return { kind: 'absent', provider, reason: (err as Error).message };
  }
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

  // `specs/Public/<Project>/features/` — the layout
  // `ah-lib/specs/Feature-Catalog.md` §"Directory Structure" states in its first
  // sentence, and which no command produced. The default used to be a flat
  // `specs/features/` with no project segment at all, so two projects
  // discovered in one tree wrote their catalogs into each other, and the Tier-1
  // document — written at `specRootForFeaturesDir(outputDir)`, i.e. `specs/` —
  // landed nowhere near the `specs/<Project>/` suite `ah spec` produced for the
  // same project. Deriving the segment puts the two commands in the same
  // directory, which is the precondition for `ah spec`'s "use the catalog if
  // available" ever having somewhere to look.
  const projectName = flagString(args, 'project-name', deriveProjectName(description));
  const outputDir = path.resolve(
    flagString(args, 'output-dir', path.join('specs', 'Public', projectName, 'features')),
  );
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

  // Every pass's per-provider findings, accumulated. The consolidation is
  // re-derived from the whole history after each pass rather than folded in
  // incrementally: attribution and the disagreement record have to be computed
  // over all the answers at once, and re-deriving is cheap and deterministic.
  const findings: ProviderFindings[] = [];
  const absences: ProviderAbsence[] = [];
  let consolidated: SweepConsolidation = consolidateSweep([], []);
  let catalog: CatalogFile[] = [];

  for (let pass = 1; pass <= iterations; pass++) {
    const label = pass === 1 ? 'Initial discovery' : 'Expanding catalog';
    console.log(`\nPass ${pass}/${iterations}: ${label}`);

    const prompt =
      pass === 1
        ? firstPass
        : renderWorkflowTemplate('feature-discovery-expand.md', {
            PROJECT_DESCRIPTION: description,
            OUTPUT_DIR: outputDir,
            EXISTING_FEATURES: existingFeaturesSummary(consolidated.features),
          });

    let results: ProviderResult[];
    try {
      // The declared shape makes the merge structural rather than textual: a
      // priority compared against a priority. A provider that cannot comply is
      // reported through its own `error` and becomes a named absence below.
      results = await deps.ask(prompt, { ...ask, schema: FEATURE_CATALOG_SCHEMA });
    } catch (err) {
      // The ask could not be ATTEMPTED at all — no engine, no provider, a
      // ceiling reached. Not a provider outcome, so it is not an absence.
      if (pass === 1) throw err;
      console.warn(`Warning: expansion pass ${pass} could not be asked, stopping iterations.`);
      console.warn(`  ${(err as Error).message}`);
      break;
    }

    const outcomes = results.map(readProvider);
    const answered = outcomes.filter(o => o.kind === 'features');
    const missing = outcomes.filter(o => o.kind === 'absent');

    // The cost, stated at the time. A run that used one of four answers and
    // said nothing about it looks exactly like a run that used all four.
    console.log(`  ${answered.length} of ${outcomes.length} providers answered`);
    for (const outcome of missing) {
      if (outcome.kind !== 'absent') continue;
      console.log(`  No findings from ${outcome.provider}: ${outcome.reason}`);
      absences.push({ provider: outcome.provider, reason: `pass ${pass}: ${outcome.reason}` });
    }

    if (answered.length === 0) {
      const reasons = outcomes
        .map(o => (o.kind === 'absent' ? `  - ${o.provider}: ${o.reason}` : ''))
        .filter(Boolean)
        .join('\n');
      const detail =
        outcomes.length === 0
          ? 'No provider answered.\n\n' +
            'To set up a browser profile:\n  ah browser-profiles create default && ah browser-profiles login\n' +
            'To use local agents:\n  add --only-agents\n' +
            'To allow managed login acquisition:\n  add --allow-login'
          : `Every provider failed while generating the feature catalog (pass ${pass}):\n${reasons}`;
      // The bootstrap pass failing is fatal — there is no catalog to keep.
      // A later pass failing is not: the catalog written so far still stands.
      if (pass === 1) throw new Error(detail);
      console.warn(`Warning: expansion pass ${pass} failed, stopping iterations.`);
      console.warn(`  ${detail}`);
      break;
    }

    for (const outcome of answered) {
      if (outcome.kind !== 'features') continue;
      console.log(`  ${outcome.provider} reported ${outcome.features.length} feature(s)`);
      findings.push({ provider: outcome.provider, features: outcome.features });
    }

    const before = consolidated.features.length;
    consolidated = consolidateSweep(findings, absences);
    const added = consolidated.features.length - before;
    console.log(`  ${added} new feature(s); ${consolidated.features.length} total`);
    if (consolidated.disagreements.length > 0) {
      console.log(
        `  ${consolidated.disagreements.length} cross-provider disagreement(s) recorded in Feature-Index.org`,
      );
    }

    // Written after every pass, so an interrupted run still leaves a catalog.
    catalog = writeCatalog(outputDir, description, consolidated);

    if (pass > 1 && added === 0 && autoHalt) {
      console.log('  No new features found — halting early.');
      break;
    }
  }

  const features = consolidated.features;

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

  // The closing line reports the SWEEP, not just the count: how many opinions
  // the catalog is built on, and which providers are not among them.
  const contributors =
    consolidated.contributors.length > 0 ? consolidated.contributors.join(', ') : 'none';
  console.log(
    `\nFeature discovery complete: ${features.length} features in ${outputDir}\n` +
      `  Consolidated from ${consolidated.contributors.length} provider(s): ${contributors}`,
  );
  if (consolidated.absences.length > 0) {
    console.log(`  ${consolidated.absences.length} provider answer(s) missing:`);
    for (const absence of consolidated.absences) {
      console.log(`    - ${absence.provider}: ${absence.reason}`);
    }
  }
  if (consolidated.disagreements.length > 0) {
    console.log(
      `  ${consolidated.disagreements.length} disagreement(s) recorded; see the Discovery Sweep section of Feature-Index.org`,
    );
  }

  // The catalog is held to its own format spec before anything is allowed to
  // depend on it. Nothing did this before: `featureToOrg` serialised whatever
  // a provider answered with, so `"priority": "P0"` and `"complexity": "large"`
  // — neither of which exists in `ah-lib/specs/Feature-Catalog.md` — reached
  // disk as `:priority: P0` and `:complexity: large`, where `consolidateSweep`
  // ranks them against values it has no order for and `ah plan` is told to
  // order milestones by them.
  //
  // Reported at the END and after the write, not before it: the write is what
  // makes a run interruptible, and a sweep worth several provider round trips
  // must not be discarded over a field a human can correct in ten seconds. The
  // command still fails, so no campaign proceeds on the assumption it passed.
  const issues = validateFeatureCatalog(catalog);
  const warnings = issues.filter(issue => issue.severity === 'warning');
  if (warnings.length > 0) {
    console.warn(`\nCatalog conformance notes:\n${formatConformanceIssues(warnings)}`);
  }
  if (conformanceErrors(issues).length > 0) {
    assertFeatureCatalog(catalog);
  }
  console.log('Catalog conforms to ah-lib/specs/Feature-Catalog.md.');
}

// Auto-run only as a script; importing it for a test must not start discovery.
if (require.main === module) {
  runLoop('research', () => executeLoop());
}
