/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Mirrors the Rust unit tests for feature parsing, provenance and org
 * serialisation.
 */

import { describe, expect, it } from 'vitest';
import {
  authoritativeProposals,
  consolidateSweep,
  developerFeatures,
  extractJsonArray,
  featureFilename,
  featureToOrg,
  generateFeatureIndex,
  parseFeatureOrigin,
  parseFeatures,
  toKebabCase,
} from '../src/features.js';

const RESPONSE = `Here is the catalog you asked for:

\`\`\`json
[
  {
    "name": "Offline-first sync",
    "description": "Edits sync when reconnecting.",
    "priority": "P0",
    "complexity": "large",
    "depends_on": ["Local Storage"],
    "acceptance_criteria": ["Edits queue offline", "Queue drains on reconnect"],
    "origin": "developer"
  },
  {
    "name": "Audit Log",
    "description": "Track who changed what.",
    "priority": "P2",
    "complexity": "medium",
    "origin": "agent",
    "authoritative_proposal": true
  }
]
\`\`\`

Let me know if you want more.`;

describe('toKebabCase', () => {
  it('lowercases and hyphenates', () => {
    expect(toKebabCase('Offline-first sync')).toBe('offline-first-sync');
    expect(toKebabCase('Audit Log')).toBe('audit-log');
  });

  it('collapses runs of separators and trims trailing ones', () => {
    expect(toKebabCase('A -- B!!')).toBe('a-b');
    expect(toKebabCase('Trailing!!!')).toBe('trailing');
  });

  it('keeps digits', () => {
    expect(toKebabCase('OAuth2 login')).toBe('oauth2-login');
  });
});

describe('extractJsonArray', () => {
  it('finds the array inside prose and fences', () => {
    expect(extractJsonArray(RESPONSE)?.startsWith('[')).toBe(true);
  });

  it('is not confused by a bracket inside a string value', () => {
    const json = extractJsonArray('[{"name":"a ] bracket"}] trailing');
    expect(json).toBe('[{"name":"a ] bracket"}]');
  });

  it('is not confused by an escaped quote', () => {
    const json = extractJsonArray(String.raw`[{"name":"say \"hi\" ]"}] tail`);
    expect(json).toBe(String.raw`[{"name":"say \"hi\" ]"}]`);
  });

  it('handles nested arrays', () => {
    expect(extractJsonArray('[[1,2],[3]] tail')).toBe('[[1,2],[3]]');
  });

  it('returns undefined when there is no array', () => {
    expect(extractJsonArray('no json here')).toBeUndefined();
    expect(extractJsonArray('[ unterminated')).toBeUndefined();
  });
});

describe('parseFeatures', () => {
  it('parses every field, with the documented defaults', () => {
    const features = parseFeatures(RESPONSE);
    expect(features).toHaveLength(2);

    const [sync, audit] = features;
    expect(sync.name).toBe('Offline-first sync');
    expect(sync.priority).toBe('P0');
    expect(sync.complexity).toBe('large');
    expect(sync.dependsOn).toEqual(['Local Storage']);
    expect(sync.acceptanceCriteria).toHaveLength(2);
    expect(sync.origin).toBe('developer');

    // Absent arrays default empty; absent priority/complexity take P3/medium.
    expect(audit.dependsOn).toEqual([]);
    expect(audit.authoritativeProposal).toBe(true);
  });

  it('defaults priority and complexity when the model omits them', () => {
    const [feature] = parseFeatures('[{"name":"Bare"}]');
    expect(feature.priority).toBe('P3');
    expect(feature.complexity).toBe('medium');
    expect(feature.origin).toBe('agent');
    expect(feature.authoritativeProposal).toBe(false);
  });

  it('never treats an unknown origin as authoritative', () => {
    expect(parseFeatureOrigin('DEVELOPER')).toBe('developer');
    expect(parseFeatureOrigin('nonsense')).toBe('agent');
    expect(parseFeatureOrigin(undefined)).toBe('agent');
    expect(parseFeatureOrigin(42)).toBe('agent');
  });

  it('ignores a proposal marker on a developer-origin feature', () => {
    // An agent may only *propose* additions; a developer feature is already
    // authoritative, so the marker is meaningless there.
    const [feature] = parseFeatures(
      '[{"name":"X","origin":"developer","authoritative_proposal":true}]',
    );
    expect(feature.authoritativeProposal).toBe(false);
  });

  it('skips entries without a name', () => {
    expect(parseFeatures('[{"description":"orphan"},{"name":"  "},{"name":"Kept"}]')).toHaveLength(
      1,
    );
  });

  it('throws when there is no array to parse', () => {
    expect(() => parseFeatures('sorry, no json')).toThrow(/Could not find a JSON array/);
  });

  it('throws on malformed JSON rather than returning nothing', () => {
    expect(() => parseFeatures('[{"name": }]')).toThrow(/Failed to parse features JSON/);
  });
});

describe('provenance selectors', () => {
  const features = parseFeatures(RESPONSE);

  it('splits the binding half from the proposals', () => {
    expect(developerFeatures(features).map(f => f.name)).toEqual(['Offline-first sync']);
    expect(authoritativeProposals(features).map(f => f.name)).toEqual(['Audit Log']);
  });
});

describe('featureToOrg', () => {
  const [sync, audit] = parseFeatures(RESPONSE);

  it('writes the properties drawer and acceptance criteria', () => {
    const org = featureToOrg(sync);
    expect(org).toContain('#+TITLE: Offline-first sync');
    expect(org).toContain(':origin: developer');
    expect(org).toContain(':priority: P0');
    expect(org).toContain(':complexity: large');
    expect(org).toContain(':depends_on: local-storage');
    expect(org).toContain('- [ ] Edits queue offline');
  });

  it('emits the proposal marker only for an agent proposal', () => {
    expect(featureToOrg(audit)).toContain(':authoritative_proposal: true');
    expect(featureToOrg(sync)).not.toContain(':authoritative_proposal:');
  });

  it('names the file after the kebab-cased title', () => {
    expect(featureFilename(sync)).toBe('offline-first-sync.org');
  });
});

// M30. Discovery fans out to N providers; it used to keep the first non-empty
// answer and discard the rest, which is redundancy rather than breadth. These
// are the rules of the consolidation that replaced it, and every one of them is
// about not losing something the sweep already paid for.
describe('consolidateSweep', () => {
  const findings = (provider: string, json: string) => ({
    provider,
    features: parseFeatures(json),
  });

  it('unions the features across providers rather than picking one', () => {
    const sweep = consolidateSweep([
      findings('alpha', '[{"name":"Offline sync"}]'),
      findings('beta', '[{"name":"Audit log"}]'),
      findings('gamma', '[{"name":"Rate limiting"}]'),
    ]);
    expect(sweep.features.map(f => f.name)).toEqual(['Offline sync', 'Audit log', 'Rate limiting']);
    expect(sweep.contributors).toEqual(['alpha', 'beta', 'gamma']);
    expect(sweep.disagreements).toEqual([]);
  });

  it('keeps a feature only ONE provider found', () => {
    // The minority finding is the entire reason to ask a fourth provider; a
    // majority rule would delete exactly the answers that justify the cost.
    const sweep = consolidateSweep([
      findings('alpha', '[{"name":"Shared"}]'),
      findings('beta', '[{"name":"Shared"}]'),
      findings('gamma', '[{"name":"Shared"},{"name":"Only gamma saw this"}]'),
    ]);
    expect(sweep.features.map(f => f.name)).toContain('Only gamma saw this');
  });

  it('attributes each feature to the providers that reported it', () => {
    const sweep = consolidateSweep([
      findings('alpha', '[{"name":"Audit Log"}]'),
      // Matched on the kebab-cased name, not the raw title.
      findings('beta', '[{"name":"audit log"}]'),
    ]);
    expect(sweep.features).toHaveLength(1);
    expect(sweep.features[0].reportedBy).toEqual(['alpha', 'beta']);
  });

  it('keeps the earlier entry when a later pass restates a feature', () => {
    const sweep = consolidateSweep([
      findings('alpha', '[{"name":"Sync","description":"full description"}]'),
      findings('alpha', '[{"name":"Sync","description":"thin"},{"name":"New"}]'),
    ]);
    expect(sweep.features.map(f => f.name)).toEqual(['Sync', 'New']);
    expect(sweep.features[0].description).toBe('full description');
  });

  it('unions the acceptance criteria and dependencies instead of taking one list', () => {
    const sweep = consolidateSweep([
      findings(
        'alpha',
        '[{"name":"Sync","depends_on":["Local Storage"],"acceptance_criteria":["Queues offline"]}]',
      ),
      findings(
        'beta',
        '[{"name":"Sync","depends_on":["Conflict UI"],"acceptance_criteria":["Queues offline","Resolves conflicts"]}]',
      ),
    ]);
    // Deduped by kebab key, but the names stay as written — `featureToOrg`
    // kebab-cases at render, as it always has.
    expect(sweep.features[0].dependsOn).toEqual(['Local Storage', 'Conflict UI']);
    expect(sweep.features[0].acceptanceCriteria).toEqual(['Queues offline', 'Resolves conflicts']);
  });

  it('records a contested priority instead of flipping a coin', () => {
    const sweep = consolidateSweep([
      findings('alpha', '[{"name":"Sync","priority":"P1"}]'),
      findings('beta', '[{"name":"Sync","priority":"P4"}]'),
    ]);
    const [disagreement] = sweep.disagreements.filter(d => d.field === 'priority');
    expect(disagreement.feature).toBe('Sync');
    expect(disagreement.positions).toEqual([
      { value: 'P1', providers: ['alpha'] },
      { value: 'P4', providers: ['beta'] },
    ]);
    // Resolved by a stated rule, and the rule is the cautious one.
    expect(disagreement.carried).toBe('P1');
    expect(sweep.features[0].priority).toBe('P1');
    expect(disagreement.rule).toMatch(/most urgent/);
  });

  it('carries the largest contested complexity estimate, and says so', () => {
    const sweep = consolidateSweep([
      findings('alpha', '[{"name":"Sync","complexity":"low"}]'),
      findings('beta', '[{"name":"Sync","complexity":"very_high"}]'),
    ]);
    expect(sweep.features[0].complexity).toBe('very_high');
    expect(sweep.disagreements.some(d => d.field === 'complexity')).toBe(true);
  });

  it('never elevates a CONTESTED origin to developer', () => {
    // One provider claiming the developer asked for something, against another
    // that says it was inferred, is precisely the claim that must not become
    // binding on a vote.
    const sweep = consolidateSweep([
      findings('alpha', '[{"name":"Sync","origin":"developer"}]'),
      findings('beta', '[{"name":"Sync","origin":"agent"}]'),
      findings('gamma', '[{"name":"Sync","origin":"developer"}]'),
    ]);
    expect(sweep.features[0].origin).toBe('agent');
    const [disagreement] = sweep.disagreements.filter(d => d.field === 'origin');
    expect(disagreement.positions).toEqual([
      { value: 'developer', providers: ['alpha', 'gamma'] },
      { value: 'agent', providers: ['beta'] },
    ]);
    expect(disagreement.carried).toBe('agent');
  });

  it('keeps a proposal marker any provider raised, since a proposal binds nothing', () => {
    const sweep = consolidateSweep([
      findings('alpha', '[{"name":"Sync"}]'),
      findings('beta', '[{"name":"Sync","authoritative_proposal":true}]'),
    ]);
    expect(sweep.features[0].authoritativeProposal).toBe(true);
    expect(sweep.disagreements.some(d => d.field === 'authoritative_proposal')).toBe(true);
  });

  it('keeps every distinct description, attributed', () => {
    const sweep = consolidateSweep([
      findings('alpha', '[{"name":"Sync","description":"Queues edits and replays them."}]'),
      findings('beta', '[{"name":"Sync","description":"A read-only offline cache."}]'),
    ]);
    expect(sweep.features[0].description).toBe('Queues edits and replays them.');
    expect(sweep.features[0].alternateDescriptions).toEqual([
      { provider: 'beta', description: 'A read-only offline cache.' },
    ]);
    const org = featureToOrg(sweep.features[0]);
    expect(org).toContain('Queues edits and replays them.');
    expect(org).toContain('A read-only offline cache.');
    expect(org).toContain(':reported_by: alpha beta');
  });

  it('passes absences through and does not count them as contributors', () => {
    const sweep = consolidateSweep(
      [findings('alpha', '[{"name":"Sync"}]')],
      [{ provider: 'delta', reason: 'timed out' }],
    );
    expect(sweep.contributors).toEqual(['alpha']);
    expect(sweep.absences).toEqual([{ provider: 'delta', reason: 'timed out' }]);
  });
});

describe('generateFeatureIndex', () => {
  it('groups by priority and links every feature', () => {
    const index = generateFeatureIndex('a note app', parseFeatures(RESPONSE));
    expect(index).toContain('Total features: 2');
    expect(index).toContain('** P0');
    expect(index).toContain('** P2');
    expect(index).toContain('[[file:offline-first-sync.org][Offline-first sync]] (large)');
  });

  // M2 asked for "Feature-Index.org with dependency graph summary" and the
  // index never read `dependsOn` at all. The M24 audit found it; these are the
  // cases that keep it found.
  it('reports the dependency graph, not only the priority grouping', () => {
    const features = parseFeatures(`[
      {"name":"Local Storage","priority":"P0","complexity":"small"},
      {"name":"Offline sync","priority":"P0","complexity":"large","depends_on":["Local Storage"]},
      {"name":"Conflict UI","priority":"P1","complexity":"medium","depends_on":["Offline sync"]}
    ]`);
    const index = generateFeatureIndex('a note app', features);

    expect(index).toContain('* Dependency Graph');
    expect(index).toContain('Roots (no dependencies): 1');
    expect(index).toContain('Features with dependencies: 2');
    // A root is where work can start.
    expect(index).toContain('[[file:local-storage.org][Local Storage]]');
    // An edge is readable without opening the feature file.
    expect(index).toContain(
      '[[file:offline-sync.org][Offline sync]] <- [[file:local-storage.org][Local Storage]]',
    );
    expect(index).toContain(
      '[[file:conflict-ui.org][Conflict UI]] <- [[file:offline-sync.org][Offline sync]]',
    );
    expect(index).not.toContain('Dangling dependencies');
  });

  it('reports a dependency on a feature the catalog does not contain', () => {
    // Dropping it would hide a discovery gap: the catalog claims an ordering
    // constraint against something nobody has written down.
    const features = parseFeatures(
      '[{"name":"Offline sync","priority":"P0","complexity":"large","depends_on":["Local Storage"]}]',
    );
    const index = generateFeatureIndex('a note app', features);

    expect(index).toContain('** Dangling dependencies');
    expect(index).toContain('local-storage');
    expect(index).toContain('local-storage (MISSING)');
    expect(index).toContain('Roots (no dependencies): 0');
  });

  // M30: the index is the file someone opens weeks later, so it is where the
  // sweep's cost and its contradictions have to be recorded. A console line
  // answers neither question once the run is over.
  it('records the sweep: who answered, who did not, and what they disputed', () => {
    const sweep = consolidateSweep(
      [
        { provider: 'alpha', features: parseFeatures('[{"name":"Sync","priority":"P1"}]') },
        { provider: 'beta', features: parseFeatures('[{"name":"Sync","priority":"P4"}]') },
      ],
      [{ provider: 'delta', reason: 'timed out after 600s' }],
    );
    const { features, ...record } = sweep;
    const index = generateFeatureIndex('a note app', features, record);

    expect(index).toContain('* Discovery Sweep');
    expect(index).toContain('Providers asked: 3');
    expect(index).toContain('alpha, beta');
    expect(index).toContain('** Absent providers (1)');
    expect(index).toContain('delta: timed out after 600s');
    expect(index).toContain('Sync — priority: alpha say P1; beta say P4.');
    expect(index).toContain('Carried: P1');
  });

  it('distinguishes "checked, none found" from "never checked"', () => {
    const agreed = consolidateSweep([
      { provider: 'alpha', features: parseFeatures('[{"name":"Sync"}]') },
    ]);
    const { features, ...record } = agreed;
    expect(generateFeatureIndex('a note app', features, record)).toContain(
      'No cross-provider contradictions were recorded.',
    );
    // Without a sweep record there is nothing to claim, so the section is absent
    // rather than asserting a clean sweep that never happened.
    expect(generateFeatureIndex('a note app', features)).not.toContain('* Discovery Sweep');
  });
});
