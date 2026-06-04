/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Template loader and placeholder substitution for the iterative-planning
 * execution mode.
 *
 * The four templates under
 * `ah-lib/workflows/iterative-planning/{outer-agent,discovery,structural-
 * review,technical-review}.md` use Jinja2-style `{{PLACEHOLDER}}` markers.
 * The driver fills them at dispatch time from the
 * `taskExecutor.iterativePlanning` bundle plus per-sub-session context.
 *
 * Resolution rules for the templates' path values:
 *
 *   1. If the bundle value already contains a `{{...}}` placeholder, it is
 *      treated as a *path* and read from disk relative to the configured
 *      repository root (or used as-is when absolute).
 *   2. If the bundle value contains no placeholders at all and looks like
 *      a prompt body rather than a path (heuristic: it spans multiple lines
 *      or is too long to be a path), it is treated as a pre-substituted
 *      prompt and returned verbatim. This handles the IP-M4 case where the
 *      `/plan` workflow resolver substituted placeholders server-side
 *      before the request reached the driver.
 *
 * @see ah-lib/workflows/iterative-planning/README.md
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M6 deliverables 1, 2
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';

import type { IterativePlanningBundle, IterativePlanningSubAgentRole } from './types.js';
import { SUB_AGENT_ROLE_TO_BUNDLE_KEY } from './types.js';

// =============================================================================
// Placeholder substitution
// =============================================================================

/**
 * Placeholder values for the outer-agent prompt and the sub-agent prompts.
 *
 * Keys correspond to the `{{NAME}}` markers used in the templates under
 * `ah-lib/workflows/iterative-planning/`. Values may be empty strings;
 * placeholders mapped to `undefined` are left unsubstituted so a downstream
 * resolver can fill them later.
 */
export interface PlaceholderValues {
  GOAL?: string;
  OUTPUT_PATH?: string;
  ITERATION_MODE?: string;
  MAX_ITERATIONS?: string;
  REPO_ROOT?: string;
  MILESTONES_SPEC_PATH?: string;
  RELATED_SPECS?: string;
  // Reviewer-only — see ah-lib/workflows/iterative-planning/README.md
  MILESTONE_FILE_PATH?: string;
  DISCOVERY_INVENTORY_PATH?: string;
  ITERATION_NUMBER?: string;
  ADDRESSED_FINDINGS?: string;
  ACCEPTABLE_CONVENTIONS?: string;
}

/**
 * Replaces every `{{NAME}}` marker in `template` with the matching value
 * from `values`. Placeholders without a corresponding value (i.e. mapped to
 * `undefined`) are left in place — this lets a partial substitution at one
 * layer pass through to a later layer.
 *
 * The placeholder syntax is strict: `{{NAME}}` with optional whitespace
 * inside the braces (e.g. `{{ NAME }}`). Names contain only A-Z, 0-9, and
 * underscore.
 */
export function substitutePlaceholders(template: string, values: PlaceholderValues): string {
  return template.replace(/\{\{\s*([A-Z_][A-Z0-9_]*)\s*\}\}/g, (match, name: string) => {
    const value = (values as Record<string, string | undefined>)[name];
    return value === undefined ? match : value;
  });
}

/**
 * Returns true if `text` contains at least one `{{...}}` placeholder.
 * Used to detect whether a bundle value is a template path / template body
 * vs. a pre-substituted prompt.
 */
export function hasPlaceholders(text: string): boolean {
  return /\{\{\s*[A-Z_][A-Z0-9_]*\s*\}\}/.test(text);
}

// =============================================================================
// Path resolution
// =============================================================================

/**
 * Resolves a path from the bundle (typically relative to repository root)
 * to an absolute path. Absolute paths pass through unchanged.
 *
 * @param value - bundle value (template path or absolute path)
 * @param repoRoot - repository root used as the base for relative paths
 */
export function resolveTemplatePath(value: string, repoRoot: string): string {
  if (path.isAbsolute(value)) {
    return value;
  }
  return path.resolve(repoRoot, value);
}

/**
 * Heuristic: treat a value as a pre-substituted prompt body (rather than a
 * path on disk) if it has a newline or is implausibly long for a path.
 *
 * Pure path values (e.g. `ah-lib/workflows/iterative-planning/outer-agent.md`)
 * are short single-line strings; prompt bodies almost always span multiple
 * lines.
 */
export function looksLikePromptBody(value: string): boolean {
  return value.includes('\n') || value.length > 1024;
}

// =============================================================================
// Loaders
// =============================================================================

/**
 * Options for {@link loadOuterAgentPrompt} and the per-role loaders below.
 */
export interface LoadTemplateOptions {
  /** Repository root used to resolve relative paths in the bundle. */
  repoRoot: string;
  /** Placeholder values to substitute into the loaded template. */
  values?: PlaceholderValues;
}

/**
 * Loads the outer-agent prompt from the bundle and substitutes placeholders.
 *
 * If the bundle's `outerAgentPrompt` already contains a prompt body (no
 * placeholders or multi-line) it is returned verbatim — placeholders, if any,
 * are still substituted from `values`.
 *
 * @param bundle - iterativePlanning bundle from the REST request
 * @param options - repo root + placeholder values
 * @returns the substituted outer-agent prompt text
 */
export async function loadOuterAgentPrompt(
  bundle: IterativePlanningBundle,
  options: LoadTemplateOptions,
): Promise<string> {
  const raw = await readBundleEntry(bundle.outerAgentPrompt, options.repoRoot);
  return substitutePlaceholders(raw, options.values ?? {});
}

/**
 * Loads the sub-agent prompt for `role` from the bundle and substitutes
 * placeholders.
 *
 * @param bundle - iterativePlanning bundle from the REST request
 * @param role - sub-agent role requested by the orchestrator
 * @param options - repo root + placeholder values
 * @returns the substituted sub-agent prompt text
 */
export async function loadSubAgentPrompt(
  bundle: IterativePlanningBundle,
  role: IterativePlanningSubAgentRole,
  options: LoadTemplateOptions,
): Promise<string> {
  const bundleKey = SUB_AGENT_ROLE_TO_BUNDLE_KEY[role];
  const entry = bundle.subAgentPrompts[bundleKey];
  const raw = await readBundleEntry(entry, options.repoRoot);
  return substitutePlaceholders(raw, options.values ?? {});
}

/**
 * Loads every sub-agent prompt declared in the bundle, returning a map
 * keyed by role. Intended for callers (e.g. the dispatcher's preload
 * helper) that want to surface template-resolution errors up front rather
 * than at first dispatch.
 */
export async function loadAllSubAgentPrompts(
  bundle: IterativePlanningBundle,
  options: LoadTemplateOptions,
): Promise<Record<IterativePlanningSubAgentRole, string>> {
  const roles: IterativePlanningSubAgentRole[] = [
    'discovery',
    'structural-review',
    'technical-review',
  ];
  const entries = await Promise.all(
    roles.map(async role => [role, await loadSubAgentPrompt(bundle, role, options)] as const),
  );
  return Object.fromEntries(entries) as Record<IterativePlanningSubAgentRole, string>;
}

// =============================================================================
// Internals
// =============================================================================

/**
 * Reads a bundle entry from disk if it's a path, or returns it verbatim if
 * it looks like a pre-substituted prompt body.
 */
async function readBundleEntry(value: string, repoRoot: string): Promise<string> {
  if (looksLikePromptBody(value)) {
    // Pre-substituted prompt body or fully-rendered template — caller already
    // did the work. Run substitutePlaceholders on the result to honour any
    // values the caller still wants to fill in.
    return value;
  }
  const abs = resolveTemplatePath(value, repoRoot);
  return fs.readFile(abs, 'utf-8');
}

// =============================================================================
// Bundle → placeholder mapping
// =============================================================================

/**
 * Builds the standard placeholder set for the outer-agent prompt from the
 * iterativePlanning bundle plus the goal text and repository root.
 *
 * The driver calls this when spawning the orchestrator. Callers that need
 * extra placeholders (e.g. reviewer-specific markers when loading the
 * structural-review template) can spread the returned object and add their
 * own keys.
 */
export function placeholdersFromBundle(args: {
  bundle: IterativePlanningBundle;
  goal: string;
  repoRoot: string;
  /** Default for `MAX_ITERATIONS` when the bundle does not set one. */
  defaultMaxIterations?: number;
}): PlaceholderValues {
  const { bundle, goal, repoRoot, defaultMaxIterations = 5 } = args;
  const values: PlaceholderValues = {
    GOAL: goal,
    OUTPUT_PATH: bundle.outputPath,
    ITERATION_MODE: bundle.iteration,
    MAX_ITERATIONS: String(bundle.maxIterations ?? defaultMaxIterations),
    REPO_ROOT: repoRoot,
  };
  if (bundle.milestonesSpecPath !== undefined) {
    values.MILESTONES_SPEC_PATH = bundle.milestonesSpecPath;
  }
  if (bundle.relatedSpecs !== undefined) {
    values.RELATED_SPECS = bundle.relatedSpecs.join(', ');
  }
  return values;
}
