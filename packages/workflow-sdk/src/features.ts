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
  /**
   * The providers that reported this feature, in the order they were asked.
   *
   * A feature one provider of four surfaced is a different finding from one all
   * four surfaced, and only the catalog can carry that distinction — by the
   * time a planner reads the file, the sweep is over. Absent on a catalog that
   * never went through a sweep (a single parse, a hand-written fixture).
   */
  reportedBy?: string[];
  /**
   * Descriptions from the OTHER providers that reported this feature.
   *
   * Kept rather than discarded: two providers describing the same feature
   * differently have found different things, and the difference is exactly what
   * the multi-modal sweep is for.
   */
  alternateDescriptions?: Array<{ provider: string; description: string }>;
}

/**
 * The shape a discovery answer must have, for `ask(prompt, { schema })`.
 *
 * Declared, rather than left to prose parsing, because the consolidation below
 * is STRUCTURAL: it compares a priority against a priority. A provider that
 * answers outside the shape is reported by the server through that result's
 * `error` — i.e. it becomes a NAMED absence, the same way a provider that timed
 * out does — instead of throwing a parse error that would take the whole pass
 * down with it.
 *
 * Only `name` is required. The schema's job is to make the answer machine-
 * readable, not to police its content: `parseFeatures` documents defaults for
 * every other field, and a stricter schema would turn a usable answer with a
 * missing complexity estimate into a missing provider.
 */
export const FEATURE_CATALOG_SCHEMA: Record<string, unknown> = {
  type: 'array',
  items: {
    type: 'object',
    required: ['name'],
    properties: {
      name: { type: 'string' },
      description: { type: 'string' },
      priority: { type: 'string' },
      complexity: { type: 'string' },
      depends_on: { type: 'array', items: { type: 'string' } },
      acceptance_criteria: { type: 'array', items: { type: 'string' } },
      origin: { type: 'string', enum: ['developer', 'agent'] },
      authoritative_proposal: { type: 'boolean' },
    },
  },
};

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
  return featuresFromValue(values);
}

/**
 * Read features out of an already-decoded JSON value.
 *
 * This is the half `parseFeatures` shares with a SCHEMA-validated answer: when
 * an ask declares `FEATURE_CATALOG_SCHEMA`, the server hands back
 * `result.value` already parsed and already validated, and re-serialising it so
 * the prose scanner can find the brackets again would be a second, weaker
 * parser over data that has already passed the real one.
 */
export function featuresFromValue(values: unknown): Feature[] {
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
  const reportedLine =
    feature.reportedBy && feature.reportedBy.length > 0
      ? `  :reported_by: ${feature.reportedBy.join(' ')}\n`
      : '';
  const criteria = feature.acceptanceCriteria.map(c => `- [ ] ${c}`).join('\n');

  // Every provider that described this feature differently is kept, attributed.
  // Collapsing them to one would throw away the part of the sweep that cost the
  // most: the second, third and fourth reading of the same thing.
  const alternates =
    feature.alternateDescriptions && feature.alternateDescriptions.length > 0
      ? '\n* Also described as\n\n' +
        feature.alternateDescriptions
          .map(alt => `** ${alt.provider}\n\n${alt.description}\n`)
          .join('\n')
      : '';

  return `#+TITLE: ${feature.name}

* Feature
  :PROPERTIES:
  :status: proposed
  :origin: ${feature.origin}
${proposalLine}  :priority: ${feature.priority}
  :complexity: ${feature.complexity}
  :depends_on: ${feature.dependsOn.map(toKebabCase).join(' ')}
${reportedLine}  :END:

${feature.description}

* Acceptance Criteria

${criteria}
${alternates}`;
}

// `mergeFeatures` used to live here: a dedupe that kept the first occurrence of
// each name and dropped every later one whole. `consolidateSweep` below
// subsumes it — same first-occurrence stability across expansion passes, but it
// keeps what the duplicate carried instead of discarding it. The old function
// is RETIRED rather than left beside the new one, because two merge
// implementations is how the discarding one comes back.

// =============================================================================
// Cross-provider consolidation
// =============================================================================

/** One provider's contribution to a discovery sweep. */
export interface ProviderFindings {
  readonly provider: string;
  readonly features: Feature[];
}

/** A provider that was asked and contributed nothing, and the stated reason. */
export interface ProviderAbsence {
  readonly provider: string;
  readonly reason: string;
}

/** One value held about a contested field, and everyone who held it. */
export interface DisagreementPosition {
  readonly value: string;
  readonly providers: string[];
}

/** Two or more providers reporting different values for one feature's field. */
export interface FeatureDisagreement {
  readonly feature: string;
  readonly field: string;
  readonly positions: DisagreementPosition[];
  /** The value the catalog carries. */
  readonly carried: string;
  /** Why that one — stated, so the resolution is reviewable rather than a flip. */
  readonly rule: string;
}

/** What a sweep produced: the union, who produced it, and what it disputed. */
export interface SweepConsolidation {
  readonly features: Feature[];
  /** Providers whose answers were read, in the order they were asked. */
  readonly contributors: string[];
  /** Providers asked whose answers were not read, each with a reason. */
  readonly absences: ProviderAbsence[];
  readonly disagreements: FeatureDisagreement[];
}

/** `P0` sorts ahead of `P3`; anything unrecognised sorts last. */
function priorityRank(priority: string): number {
  const match = /^[pP]?(\d+)$/.exec(priority.trim());
  return match ? Number(match[1]) : Number.MAX_SAFE_INTEGER;
}

/** Both complexity vocabularies the catalog has been written in. */
const COMPLEXITY_ORDER = [
  'trivial',
  'tiny',
  'small',
  'low',
  'medium',
  'large',
  'high',
  'very_high',
];

function complexityRank(complexity: string): number {
  return COMPLEXITY_ORDER.indexOf(complexity.trim().toLowerCase());
}

/** Union a list of strings, keeping first-seen order, deduped by `key`. */
function unionBy<T>(values: T[], key: (value: T) => string): T[] {
  const seen = new Set<string>();
  const out: T[] = [];
  for (const value of values) {
    const k = key(value);
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(value);
  }
  return out;
}

/**
 * Merge every provider's findings into one catalog, keeping all of them.
 *
 * A fan-out that returns the first non-empty answer costs N providers and
 * yields one opinion. This is the other half: the union across providers, with
 * three rules that are all about not losing information.
 *
 * - A feature only one provider found is IN. Breadth is the point; a majority
 *   vote over four providers would delete precisely the findings that made the
 *   fourth provider worth asking.
 * - Lists (dependencies, acceptance criteria) and descriptions UNION. Two
 *   providers writing different acceptance criteria for the same feature have
 *   each found something; keeping one list would be an arbitrary deletion.
 * - Scalars (priority, complexity, origin, the proposal marker) cannot union,
 *   so a contested one is RECORDED as a disagreement — every position, every
 *   provider that held it, the value carried and the rule that chose it. The
 *   caller can then print it, and a reader can overrule it. What must not
 *   happen is the silent flip: two providers contradicting each other and a
 *   catalog that shows one number with no trace of the other.
 *
 * Absences are passed through untouched. They are the sweep's other honest
 * half: a 3-of-4 run is a success that has to say which one is missing.
 */
export function consolidateSweep(
  findings: ProviderFindings[],
  absences: ProviderAbsence[] = [],
): SweepConsolidation {
  const order: string[] = [];
  const groups = new Map<string, Array<{ provider: string; feature: Feature }>>();

  for (const { provider, features } of findings) {
    for (const feature of features) {
      const key = toKebabCase(feature.name);
      let group = groups.get(key);
      if (!group) {
        group = [];
        groups.set(key, group);
        order.push(key);
      }
      group.push({ provider, feature });
    }
  }

  const disagreements: FeatureDisagreement[] = [];
  const merged: Feature[] = [];

  for (const key of order) {
    const group = groups.get(key) ?? [];
    const first = group[0].feature;
    const providers = unionBy(
      group.map(entry => entry.provider),
      provider => provider,
    );

    /**
     * Read one field across the group: agreed values pass through, contested
     * ones are recorded and resolved by `choose`.
     */
    function decide<T>(
      field: string,
      read: (feature: Feature) => T,
      render: (value: T) => string,
      choose: (values: T[]) => T,
      rule: string,
    ): T {
      const positions = new Map<string, { value: T; providers: string[] }>();
      for (const entry of group) {
        const value = read(entry.feature);
        const label = render(value);
        const seat = positions.get(label);
        if (seat) {
          if (!seat.providers.includes(entry.provider)) seat.providers.push(entry.provider);
        } else {
          positions.set(label, { value, providers: [entry.provider] });
        }
      }
      if (positions.size <= 1) return read(first);

      const carried = choose([...positions.values()].map(seat => seat.value));
      disagreements.push({
        feature: first.name,
        field,
        positions: [...positions.entries()].map(([value, seat]) => ({
          value,
          providers: seat.providers,
        })),
        carried: render(carried),
        rule,
      });
      return carried;
    }

    const priority = decide(
      'priority',
      feature => feature.priority,
      value => value,
      values => values.reduce((a, b) => (priorityRank(b) < priorityRank(a) ? b : a)),
      'carried the most urgent position — a feature one provider calls critical is not one to schedule late on another provider’s say-so',
    );
    const complexity = decide(
      'complexity',
      feature => feature.complexity,
      value => value,
      values => values.reduce((a, b) => (complexityRank(b) > complexityRank(a) ? b : a)),
      'carried the largest estimate — an underestimate is the one that breaks a plan',
    );
    const origin = decide<FeatureOrigin>(
      'origin',
      feature => feature.origin,
      value => value,
      // Never silently authoritative: a CONTESTED claim that the developer
      // asked for something is exactly the claim that must not become binding
      // on a majority vote. It stays a proposal until a developer says
      // otherwise, and the contradiction is on the record for them to read.
      () => 'agent',
      'carried `agent` — a contested claim of developer provenance is not elevated without the developer',
    );
    const proposal = decide(
      'authoritative_proposal',
      feature => feature.authoritativeProposal && feature.origin === 'agent',
      value => String(value),
      values => values.some(Boolean),
      'carried `true` — a proposal is non-binding and pending confirmation, so recording it discards nothing',
    );

    // Descriptions are prose, so they are neither unioned into one field nor
    // voted on: the first reporter's is the body, and every DIFFERENT one is
    // kept beside it, attributed.
    const alternates = unionBy(
      group
        .slice(1)
        .filter(
          entry =>
            entry.feature.description.trim() !== '' &&
            entry.feature.description.trim() !== first.description.trim(),
        )
        .map(entry => ({ provider: entry.provider, description: entry.feature.description })),
      alt => alt.description.trim(),
    );

    const feature: Feature = {
      name: first.name,
      description: first.description,
      priority,
      complexity,
      dependsOn: unionBy(
        group.flatMap(entry => entry.feature.dependsOn),
        toKebabCase,
      ),
      acceptanceCriteria: unionBy(
        group.flatMap(entry => entry.feature.acceptanceCriteria),
        criterion => criterion.trim().toLowerCase(),
      ),
      origin,
      authoritativeProposal: proposal && origin === 'agent',
      reportedBy: providers,
    };
    if (alternates.length > 0) feature.alternateDescriptions = alternates;
    merged.push(feature);
  }

  return {
    features: merged,
    contributors: unionBy(
      findings.map(entry => entry.provider),
      provider => provider,
    ),
    absences: unionBy(absences, absence => `${absence.provider} ${absence.reason}`),
    disagreements,
  };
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
export function generateFeatureIndex(
  description: string,
  features: Feature[],
  sweep?: Omit<SweepConsolidation, 'features'>,
): string {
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

  if (sweep) lines.push(...sweepSection(sweep));

  return lines.join('\n');
}

/**
 * The record of what the sweep cost and what it disputed.
 *
 * It lives in the index, not in a log, because the index is the file someone
 * opens weeks later — and the two questions that outlive the run are "how many
 * opinions is this catalog built on?" and "where did they disagree?". A run
 * that answered both only on a console has answered neither.
 */
function sweepSection(sweep: Omit<SweepConsolidation, 'features'>): string[] {
  const asked = sweep.contributors.length + sweep.absences.length;
  const lines = [
    '* Discovery Sweep',
    '',
    `Providers asked: ${asked}`,
    `Providers whose findings are in this catalog: ${sweep.contributors.length}` +
      (sweep.contributors.length > 0 ? ` — ${sweep.contributors.join(', ')}` : ''),
    '',
  ];

  if (sweep.absences.length > 0) {
    lines.push(
      `** Absent providers (${sweep.absences.length})`,
      '',
      '   Asked, and not represented below. Named rather than dropped: a sweep',
      '   missing a provider is narrower than it looks, and a reader cannot tell',
      '   from the catalog alone.',
      '',
    );
    for (const absence of sweep.absences) {
      lines.push(`   - ${absence.provider}: ${absence.reason}`);
    }
    lines.push('');
  }

  lines.push('** Cross-provider disagreements', '');
  if (sweep.disagreements.length === 0) {
    // "Checked, and found none" must not read the same as "never checked".
    lines.push('   No cross-provider contradictions were recorded.', '');
    return lines;
  }

  lines.push(
    '   Two providers reporting different values for the same feature is a',
    '   finding, not a tie to break quietly. Every position is named with the',
    '   providers that held it, and the value the catalog carries is stated with',
    '   the rule that chose it — so it can be overruled by whoever reads this.',
    '',
  );
  for (const disagreement of sweep.disagreements) {
    const positions = disagreement.positions
      .map(position => `${position.providers.join(', ')} say ${position.value}`)
      .join('; ');
    lines.push(
      `   - ${disagreement.feature} — ${disagreement.field}: ${positions}.`,
      `     Carried: ${disagreement.carried} (${disagreement.rule}).`,
    );
  }
  lines.push('');
  return lines;
}
