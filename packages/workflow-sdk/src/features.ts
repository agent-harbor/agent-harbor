/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feature-catalog format `ah research` produces, per
 * `ah-lib/specs/Feature-Catalog.md`: parsing a model's JSON answer into
 * features, and serialising each one as the org file the rest of the toolchain
 * reads.
 */

/** `:origin:` — developer-stated (binding) vs agent-discovered (revisable). */
export type FeatureOrigin = 'developer' | 'agent';

export interface Feature {
  name: string;
  description: string;
  priority: string;
  complexity: string;
  dependsOn: string[];
  acceptanceCriteria: string[];
  origin: FeatureOrigin;
  /** An agent's claim that this belongs in the developer's authoritative set. */
  authoritativeProposal: boolean;
}

/** Anything unrecognised is `agent` — never silently authoritative. */
export function parseFeatureOrigin(raw: unknown): FeatureOrigin {
  return typeof raw === 'string' && raw.trim().toLowerCase() === 'developer'
    ? 'developer'
    : 'agent';
}

/** Convert a name to the kebab-case basename its file is stored under. */
export function toKebabCase(name: string): string {
  const mapped = [...name.toLowerCase()].map(c => (/[\p{L}\p{N}]/u.test(c) ? c : '-')).join('');

  let result = '';
  let prevHyphen = false;
  for (const c of mapped) {
    if (c === '-') {
      if (!prevHyphen && result.length > 0) result += '-';
      prevHyphen = true;
    } else {
      result += c;
      prevHyphen = false;
    }
  }
  return result.replace(/-+$/, '');
}

/** The catalog filename for a feature. */
export function featureFilename(feature: Feature): string {
  return `${toKebabCase(feature.name)}.org`;
}

/**
 * Extract the first top-level JSON array from a model response.
 *
 * Models wrap JSON in prose, fences, or both, and a bracket inside a string
 * value must not end the scan — so this tracks string state and escapes
 * rather than reaching for the last `]`.
 */
export function extractJsonArray(content: string): string | undefined {
  const start = content.indexOf('[');
  if (start < 0) return undefined;

  let depth = 0;
  let inString = false;
  let escaped = false;

  for (let i = start; i < content.length; i++) {
    const c = content[i];

    if (escaped) {
      escaped = false;
      continue;
    }
    if (c === '\\' && inString) {
      escaped = true;
      continue;
    }
    if (c === '"') {
      inString = !inString;
      continue;
    }
    if (inString) continue;

    if (c === '[') depth++;
    else if (c === ']') {
      depth--;
      if (depth === 0) return content.slice(start, i + 1);
    }
  }
  return undefined;
}

/** Parse the feature array out of a model response. */
export function parseFeatures(content: string): Feature[] {
  const json = extractJsonArray(content);
  if (!json) {
    throw new Error('Could not find a JSON array in the AI response');
  }

  let values: unknown;
  try {
    values = JSON.parse(json);
  } catch (err) {
    throw new Error(`Failed to parse features JSON from AI response: ${(err as Error).message}`);
  }
  if (!Array.isArray(values)) {
    throw new Error('The AI response did not contain a JSON array of features');
  }

  const features: Feature[] = [];
  for (const raw of values) {
    if (typeof raw !== 'object' || raw === null) continue;
    const value = raw as Record<string, unknown>;

    const name = typeof value.name === 'string' ? value.name : '';
    if (name.trim() === '') continue;

    const strings = (key: string): string[] =>
      Array.isArray(value[key])
        ? (value[key] as unknown[]).filter((v): v is string => typeof v === 'string')
        : [];

    const origin = parseFeatureOrigin(value.origin);

    features.push({
      name,
      description: typeof value.description === 'string' ? value.description : '',
      priority: typeof value.priority === 'string' ? value.priority : 'P3',
      complexity: typeof value.complexity === 'string' ? value.complexity : 'medium',
      dependsOn: strings('depends_on'),
      acceptanceCriteria: strings('acceptance_criteria'),
      origin,
      // A developer-origin feature is authoritative outright, so a proposal
      // marker on it means nothing — an agent may only *propose* additions.
      authoritativeProposal: value.authoritative_proposal === true && origin === 'agent',
    });
  }
  return features;
}

/** Serialise a feature as its catalog org file. */
export function featureToOrg(feature: Feature): string {
  const proposalLine = feature.authoritativeProposal ? '  :authoritative_proposal: true\n' : '';
  const criteria = feature.acceptanceCriteria.map(c => `- [ ] ${c}`).join('\n');

  return `#+TITLE: ${feature.name}

* Feature
  :PROPERTIES:
  :status: proposed
  :origin: ${feature.origin}
${proposalLine}  :priority: ${feature.priority}
  :complexity: ${feature.complexity}
  :depends_on: ${feature.dependsOn.map(toKebabCase).join(' ')}
  :END:

${feature.description}

* Acceptance Criteria

${criteria}
`;
}

/**
 * Merge newly-discovered features into the catalog, keeping the first
 * occurrence of each name.
 *
 * Expansion passes re-report features they have already seen; taking the
 * earlier entry keeps the catalog stable across passes instead of letting a
 * later, thinner restatement overwrite a fuller one.
 */
export function mergeFeatures(existing: Feature[], discovered: Feature[]): Feature[] {
  const seen = new Set(existing.map(f => toKebabCase(f.name)));
  const merged = [...existing];
  for (const feature of discovered) {
    const key = toKebabCase(feature.name);
    if (seen.has(key)) continue;
    seen.add(key);
    merged.push(feature);
  }
  return merged;
}

/** Features the developer stated, which the Tier-1 document treats as binding. */
export function developerFeatures(features: Feature[]): Feature[] {
  return features.filter(feature => feature.origin === 'developer');
}

/** Agent proposals for the authoritative set, pending developer confirmation. */
export function authoritativeProposals(features: Feature[]): Feature[] {
  return features.filter(feature => feature.origin === 'agent' && feature.authoritativeProposal);
}

/**
 * The catalog index: features grouped by priority, plus the dependency graph.
 *
 * The graph half is what M2's deliverable asks for and what the M24 sweep found
 * missing — the index grouped on priority and never read `dependsOn` at all, so
 * the one question an index is for ("what has to exist before this can") could
 * only be answered by opening every feature file. Three things are reported,
 * and each of them is a question a planner asks before ordering work:
 *
 * - the ROOTS: features that depend on nothing, i.e. where work can start;
 * - the EDGES, one line per feature that has any, so the ordering is readable
 *   without opening a file;
 * - DANGLING references — a `:depends_on:` naming a feature the catalog does
 *   not contain. Those are reported rather than dropped, because a dependency
 *   on something that does not exist is a discovery gap, and silently omitting
 *   it from the graph is exactly how it stays invisible.
 *
 * Cycles are NOT resolved here. The index reports the edges it was given; a
 * cyclic catalog is a finding for the completeness campaign, not something an
 * index should quietly linearise.
 */
export function generateFeatureIndex(description: string, features: Feature[]): string {
  const lines = [
    '#+TITLE: Feature Index',
    '',
    `Feature catalog for: ${description}`,
    '',
    `Total features: ${features.length}`,
    '',
    '* Features',
    '',
  ];

  const priorities = [...new Set(features.map(f => f.priority))].sort();
  for (const priority of priorities) {
    lines.push(`** ${priority}`, '');
    for (const feature of features.filter(f => f.priority === priority)) {
      const basename = toKebabCase(feature.name);
      lines.push(`   - [[file:${basename}.org][${feature.name}]] (${feature.complexity})`);
    }
    lines.push('');
  }

  const known = new Map(features.map(f => [toKebabCase(f.name), f.name] as const));
  const roots = features.filter(f => f.dependsOn.length === 0);
  const dependents = features.filter(f => f.dependsOn.length > 0);
  const dangling = new Set<string>();
  for (const feature of dependents) {
    for (const dep of feature.dependsOn) {
      if (!known.has(toKebabCase(dep))) dangling.add(toKebabCase(dep));
    }
  }

  lines.push('* Dependency Graph', '');
  lines.push(
    `Roots (no dependencies): ${roots.length}`,
    `Features with dependencies: ${dependents.length}`,
    '',
  );

  if (roots.length > 0) {
    lines.push('** Roots', '');
    for (const feature of roots) {
      lines.push(`   - [[file:${toKebabCase(feature.name)}.org][${feature.name}]]`);
    }
    lines.push('');
  }

  if (dependents.length > 0) {
    lines.push('** Edges', '');
    for (const feature of dependents) {
      const deps = feature.dependsOn
        .map(dep => {
          const key = toKebabCase(dep);
          return known.has(key) ? `[[file:${key}.org][${known.get(key)}]]` : `${key} (MISSING)`;
        })
        .join(', ');
      lines.push(`   - [[file:${toKebabCase(feature.name)}.org][${feature.name}]] <- ${deps}`);
    }
    lines.push('');
  }

  if (dangling.size > 0) {
    lines.push('** Dangling dependencies', '');
    lines.push(
      '   These are named by a `:depends_on:` but have no feature file. Each is',
      '   a gap in the catalog rather than an ordering constraint that can be met.',
      '',
    );
    for (const key of [...dangling].sort()) {
      lines.push(`   - ${key}`);
    }
    lines.push('');
  }

  return lines.join('\n');
}
