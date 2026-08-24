/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The refinement campaign's COMMAND SURFACE, declared once for all three
 * domains.
 *
 * `ah spec refine`, `ah research refine` and `ah plan refine` are one engine —
 * `ah-lib/loops/refinement.ts` runs the round, `packages/workflow-sdk/ledger.ts`
 * evaluates the gate, and only the ledger path, the column vocabulary and the
 * reviewer's framing differ. This module is the half of that sharing which lives
 * in the routers: the flags a campaign accepts, how they are forwarded, and
 * which loop script an action reaches.
 *
 * It exists because the alternative is three copies. A router that declared its
 * own `--reviewers` would be a second place to fix when the roster contract
 * changes, and a router that picked its own loop script would be a second
 * refinement engine the moment somebody pointed it somewhere else — which is the
 * duplicated-rule defect this campaign has closed one instance of per milestone
 * since M15. There is one table below and three consumers.
 */

import type { RefinementDomain } from './ledger.js';

/** One option in the shared campaign surface. */
export interface RefinementOptionSpec {
  flags: string;
  description: string;
  /** Collect every occurrence rather than keeping only the last. */
  repeatable?: boolean;
}

/**
 * Every flag a refinement campaign accepts, in one list.
 *
 * Deliberately EXCLUDES the provider fan-out flags (`--service`, `--all`,
 * `--include`, `--exclude`, `--allow-login`, `--browser-profile`, `--timeout`,
 * `--stream`). Those predate the refinement lifecycle, each router already
 * declares them, and the three routers do not agree on whether `--include` is
 * repeatable — folding them in here would silently change `ah research`'s
 * generation surface, which is not this milestone's business.
 */
export const REFINEMENT_CAMPAIGN_OPTIONS: readonly RefinementOptionSpec[] = [
  { flags: '--loop <mode>', description: 'Loop mode (rigid|smart|agentic)' },
  { flags: '--review-only', description: 'Review only flag' },
  { flags: '--apply-findings <file>', description: 'Apply findings file path' },
  {
    flags: '--reviewers <spec>',
    description: 'Reviewer as provider[:persona] (repeatable)',
    repeatable: true,
  },
  {
    flags: '--bundles <name>',
    description: 'Subsystem bundle to refine (repeatable)',
    repeatable: true,
  },
  { flags: '--rounds <n>', description: 'Cap the campaign at N rounds per subsystem' },
  { flags: '--until-converged', description: 'Run to the convergence gate (default)' },
  { flags: '--guidance <text>', description: 'Operator steering guidance for the campaign' },
  {
    flags: '--work-dir <dir>',
    description: 'Directory for bundles, reviews and round artifacts',
  },
  { flags: '--project-dir <dir>', description: 'Directory the refined documents live in' },
  {
    flags: '--delivery <mode>',
    description: 'How applied edits reach you (commit|no-commit|branch|pr)',
  },
  { flags: '--deep-research', description: 'Dispatch reviews in deep-research modality' },
  { flags: '--deep-think', description: 'Dispatch reviews in deep-think modality (default)' },
  { flags: '--instant', description: 'Dispatch reviews in instant modality' },
  { flags: '--ledger-root <dir>', description: 'Directory holding the refinement ledger' },
  { flags: '--agent <name>', description: 'Campaign agent for the agentic supervisor' },
  { flags: '--pin-agent', description: 'Force the campaign agent for every role' },
  { flags: '--workspace <dir>', description: 'Repository working copy the campaign runs in' },
  { flags: '--model <name>', description: 'Model override for the supervising agent' },
  { flags: '--working-copy <mode>', description: 'Working-copy isolation for the supervisor' },
  { flags: '--max-relaunches <n>', description: 'Relaunch budget for the crash watchdog' },
  { flags: '--auto-answer <set>', description: 'Manager consent boundary for the campaign' },
  { flags: '--remote-server <url>', description: 'Campaign REST server (skips auto-start)' },
  { flags: '--dry-run', description: 'Render the driver prompt and exit' },
  { flags: '--output-dir <dir>', description: 'Output directory' },
  { flags: '--project-name <name>', description: 'Project name' },
  { flags: '--with-agents', description: 'Include local agents' },
  { flags: '--only-agents', description: 'Only use local agents' },
  { flags: '--json', description: 'Machine-readable status output' },
];

/** Just enough of `Workflow` to declare options against, without importing it. */
export interface RefinementOptionTarget {
  addOption(
    flags: string,
    description: string,
    options?: { repeatable?: boolean },
  ): RefinementOptionTarget;
}

/**
 * Declare the campaign surface on a router.
 *
 * `alreadyDeclared` names the long options the router carries for its OWN
 * reasons (`ah research --model` predates refinement, `ah plan --dry-run` means
 * something in the generation pipeline). Commander refuses a duplicate, and
 * silently redefining one router's flag from here would be a worse cure than
 * the disease, so those are skipped rather than overridden.
 *
 * Skipping a DECLARATION does not skip its forwarding:
 * {@link forwardRefinementCampaignFlags} still emits every flag in the table, so
 * a router that also forwarded one by hand would emit it twice.
 */
export function addRefinementCampaignOptions(
  target: RefinementOptionTarget,
  alreadyDeclared: readonly string[] = [],
): void {
  const skip = new Set(alreadyDeclared);
  for (const option of REFINEMENT_CAMPAIGN_OPTIONS) {
    const name = option.flags.match(/--([a-zA-Z0-9-]+)/)?.[1];
    if (name && skip.has(name)) continue;
    target.addOption(
      option.flags,
      option.description,
      option.repeatable ? { repeatable: true } : undefined,
    );
  }
}

/** commander camel-cases long options; `--deep-research` arrives as `deepResearch`. */
function camel(flag: string): string {
  return flag.replace(/-([a-z0-9])/g, (_, c: string) => c.toUpperCase());
}

/**
 * Forward the campaign flags a router parsed, in the shape the loop scripts read.
 *
 * Value-taking options become `--flag=value`; boolean ones are pushed when
 * present. Repeatable ones keep every value: commander gives an array, and
 * collapsing it would drop reviewers from a roster the convergence gate counts.
 */
export function forwardRefinementCampaignFlags(args: Record<string, unknown>): string[] {
  const forwarded: string[] = [];
  for (const option of REFINEMENT_CAMPAIGN_OPTIONS) {
    const long = option.flags.match(/--([a-zA-Z0-9-]+)/)?.[1];
    if (!long) continue;
    const value = args[camel(long)];
    if (value === undefined || value === null || value === false) continue;
    if (option.repeatable) {
      for (const entry of value as string[]) forwarded.push(`--${long}=${entry}`);
    } else if (option.flags.includes('<')) {
      forwarded.push(`--${long}=${String(value)}`);
    } else if (value === true) {
      forwarded.push(`--${long}`);
    }
  }
  return forwarded;
}

/** The refinement lifecycle's actions, shared by every domain's router. */
export const REFINEMENT_ACTIONS = ['refine', 'consolidate', 'status'] as const;
export type RefinementAction = (typeof REFINEMENT_ACTIONS)[number];

/**
 * The ONE loop script an action reaches — the whole point of this module.
 *
 * All three domains route to the same entry scripts and are told apart by
 * `--domain`. If this ever grows a per-domain branch, the campaign has two
 * refinement engines again.
 *
 * Returns `undefined` for an action this table does not own, so a router can
 * fall through to its own generation pipeline (`new`) rather than being forced
 * to guess.
 */
export function refinementLoopScript(
  action: string,
  args: Record<string, unknown>,
): string | undefined {
  const dist = 'ah-lib/dist/loops';
  switch (action) {
    case 'refine':
      if (args.reviewOnly) return `${dist}/subcommands/spec-review-only.js`;
      if (args.applyFindings) return `${dist}/subcommands/spec-apply-findings.js`;
      if (args.loop === 'rigid') return `${dist}/rigid/spec-refine.js`;
      if (args.loop === 'smart') return `${dist}/smart/spec-refine.js`;
      // The supervising-agent campaign. The script reads `--loop` and picks the
      // watchdog's completion contract from it (see `completionProbeFor`), so a
      // gate-driven mode routed here keeps its deterministic stop.
      return `${dist}/agentic/spec-refine.js`;
    case 'consolidate':
      return `${dist}/smart/spec-consolidate.js`;
    case 'status':
      return `${dist}/subcommands/spec-status.js`;
    default:
      return undefined;
  }
}

/**
 * The `--domain` token a router states about itself.
 *
 * A function rather than a literal at each call site so the spelling the loop
 * parses and the spelling the router emits cannot drift.
 */
export function domainFlag(domain: RefinementDomain): string {
  return `--domain=${domain}`;
}
