/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature Catalog view-model (specs/Feature-Catalog-WebUI.md,
 * specs/Specialized-Spec-Renderers.md § Feature catalog).
 *
 * Pure: parses the catalog's org files (ah-lib/specs/Feature-Catalog.md), and
 * derives what the renderer shows from the parsed features — the priority
 * groups in dependency order, the dependency graph's layers, the milestone
 * mapping with its ordering problems, the semantic diff against the catalog
 * before the session's changes, the operator's edits (UI actions, and the
 * structural drawer edit they make) and the Manager turn that carries the
 * operator's staged comments. No DOM, no signals, no fetching.
 */

import { format, t, tn } from '../l10n';

// =============================================================================
// Types
// =============================================================================

export type FeatureStatus = 'proposed' | 'approved' | 'in_progress' | 'completed' | 'deferred';
/** P1 (highest) through P10 (lowest/de-prioritized) */
export type FeaturePriority = 'P1' | 'P2' | 'P3' | 'P4' | 'P5' | 'P6' | 'P7' | 'P8' | 'P9' | 'P10';
export type FeatureComplexity = 'trivial' | 'low' | 'medium' | 'high' | 'very_high';
export type FeatureOrigin = 'developer' | 'agent';
/** Coarse: five levels (the default); fine: all ten (Feature-Catalog-WebUI.md § Priority Scale Precision). */
export type PriorityPrecision = 'coarse' | 'fine';

/** Coarse mode shows only these 5 levels */
export const COARSE_PRIORITIES: FeaturePriority[] = ['P1', 'P3', 'P5', 'P7', 'P10'];
/** Fine mode shows all 10 levels */
export const FINE_PRIORITIES: FeaturePriority[] = [
  'P1',
  'P2',
  'P3',
  'P4',
  'P5',
  'P6',
  'P7',
  'P8',
  'P9',
  'P10',
];

export const FEATURE_STATUSES: readonly FeatureStatus[] = [
  'proposed',
  'approved',
  'in_progress',
  'completed',
  'deferred',
];

export interface AcceptanceCriterion {
  text: string;
  done: boolean;
}

export interface FeatureEntry {
  /** The file's basename without `.org` (what `:depends_on:` names). */
  id: string;
  /** `#+TITLE:`. */
  name: string;
  /** The short description paragraph after the Feature drawer. */
  description: string;
  status: FeatureStatus;
  priority: FeaturePriority;
  complexity: FeatureComplexity;
  dependsOn: string[];
  milestone?: string;
  acceptanceCriteria?: AcceptanceCriterion[];
  /** The repository-relative file, when parsed from one. */
  path?: string;
  origin?: FeatureOrigin;
  estimatedEffort?: string;
  reportedBy?: string[];
  /** `* Technical Description`, org source as written. */
  technical?: string;
  /** `* Related Specs`, org source as written. */
  relatedSpecs?: string;
  /** `* Notes`, org source as written. */
  notes?: string;
}

// =============================================================================
// Parsing (ah-lib/specs/Feature-Catalog.md § Feature File Format)
// =============================================================================

const FEATURE_FILE = /(^|\/)features\/([^/]+)\.org$/;
export const FEATURE_INDEX_NAME = 'Feature-Index.org';

/** The catalog directory a path belongs to (`specs/<Project>/features`), or undefined. */
export function featureCatalogDir(path: string): string | undefined {
  const m = FEATURE_FILE.exec(path);
  if (!m) return undefined;
  return path.slice(0, path.length - `${m[2]}.org`.length - 1);
}

/** Whether `path` is a catalog's index (`Feature-Index.org`). */
export function isFeatureIndex(path: string): boolean {
  return path.endsWith(`/${FEATURE_INDEX_NAME}`) || path === FEATURE_INDEX_NAME;
}

/** The file format's marker: a `* Feature` heading whose drawer has `:priority:` or `:status:`. */
export function hasFeatureMarkers(text: string): boolean {
  const at = text.search(/^\*\s+Feature\s*$/m);
  if (at < 0) return false;
  return /^\s*:(priority|status):/m.test(text.slice(at, at + 2000));
}

const PRIORITY_RE = /^P(10|[1-9])$/;
const COMPLEXITIES: readonly FeatureComplexity[] = [
  'trivial',
  'low',
  'medium',
  'high',
  'very_high',
];

function basename(path: string): string {
  const name = path.slice(path.lastIndexOf('/') + 1);
  return name.endsWith('.org') ? name.slice(0, -4) : name;
}

function dedentBlock(lines: string[]): string {
  const indents = lines.filter(l => l.trim() !== '').map(l => /^ */.exec(l)![0].length);
  const cut = indents.length ? Math.min(...indents) : 0;
  return lines
    .map(l => l.slice(Math.min(cut, /^ */.exec(l)![0].length)))
    .join('\n')
    .trim();
}

/**
 * One feature file. Lenient where the format is strict (an unknown status
 * reads as proposed, a missing priority as P5), so an agent's half-written
 * file still shows; undefined only when the file is no feature at all.
 */
export function parseFeatureFile(path: string, text: string): FeatureEntry | undefined {
  if (!hasFeatureMarkers(text)) return undefined;
  const lines = text.replace(/\r\n?/g, '\n').split('\n');
  const title = /^#\+title:\s*(.*)$/im.exec(text)?.[1]?.trim();
  const sections = new Map<string, string[]>();
  let current: string[] | undefined;
  for (const line of lines) {
    const heading = /^\*\s+(.+?)\s*$/.exec(line);
    if (heading) {
      current = [];
      sections.set(heading[1]!.toLowerCase(), current);
      continue;
    }
    current?.push(line);
  }
  const feature = sections.get('feature') ?? [];
  const props = new Map<string, string>();
  const description: string[] = [];
  let inDrawer = false;
  for (const line of feature) {
    const trimmed = line.trim();
    if (/^:properties:$/i.test(trimmed)) {
      inDrawer = true;
      continue;
    }
    if (inDrawer) {
      if (/^:end:$/i.test(trimmed)) inDrawer = false;
      else {
        const p = /^:([\w-]+):\s*(.*)$/.exec(trimmed);
        if (p) props.set(p[1]!.toLowerCase(), p[2]!.trim());
      }
      continue;
    }
    description.push(trimmed);
  }
  const status = props.get('status') as FeatureStatus | undefined;
  const priority = props.get('priority')?.toUpperCase();
  const complexity = props.get('complexity') as FeatureComplexity | undefined;
  const origin = props.get('origin');
  const words = (v: string | undefined) => (v ? v.split(/[\s,]+/).filter(Boolean) : []);
  const criteria: AcceptanceCriterion[] = [];
  for (const line of sections.get('acceptance criteria') ?? []) {
    const item = /^\s*[-+]\s+(?:\[([ xX-])\]\s+)?(.+)$/.exec(line);
    if (item) criteria.push({ text: item[2]!.trim(), done: item[1] === 'x' || item[1] === 'X' });
  }
  const block = (name: string) => {
    const body = sections.get(name);
    if (!body) return undefined;
    const text = dedentBlock(body);
    return text === '' ? undefined : text;
  };
  const entry: FeatureEntry = {
    id: basename(path),
    name: title || basename(path),
    description: description.join(' ').replace(/\s+/g, ' ').trim(),
    status: status && FEATURE_STATUSES.includes(status) ? status : 'proposed',
    priority: priority && PRIORITY_RE.test(priority) ? (priority as FeaturePriority) : 'P5',
    complexity: complexity && COMPLEXITIES.includes(complexity) ? complexity : 'medium',
    dependsOn: words(props.get('depends_on')),
    acceptanceCriteria: criteria,
    path,
  };
  const milestone = props.get('milestone');
  if (milestone) entry.milestone = milestone;
  if (origin === 'developer' || origin === 'agent') entry.origin = origin;
  const effort = props.get('estimated_effort');
  if (effort) entry.estimatedEffort = effort;
  const reported = words(props.get('reported_by'));
  if (reported.length) entry.reportedBy = reported;
  const technical = block('technical description');
  if (technical) entry.technical = technical;
  const related = block('related specs');
  if (related) entry.relatedSpecs = related;
  const notes = block('notes');
  if (notes) entry.notes = notes;
  return entry;
}

/**
 * The feature ids `Feature-Index.org` lists: its `[[file:<id>.org]…]` links,
 * else the first cell of its summary table's rows. The index is how the
 * renderer finds the catalog's unchanged files (the session file route reads
 * a file by path; it does not list a directory).
 */
export function parseFeatureIndex(text: string): string[] {
  const ids = new Set<string>();
  for (const m of text.matchAll(/\[\[(?:file:)?(?:\.\/)?([\w.-]+)\.org\](?:\[[^\]]*\])?\]/g)) {
    if (m[1] !== 'Feature-Index') ids.add(m[1]!);
  }
  if (ids.size > 0) return [...ids];
  for (const line of text.split('\n')) {
    const row = /^\s*\|\s*([a-z0-9][a-z0-9-]*)\s*\|/.exec(line);
    if (row && !/^-+$/.test(row[1]!)) ids.add(row[1]!);
  }
  return [...ids];
}

// =============================================================================
// Priorities
// =============================================================================

export function priorityNumber(p: FeaturePriority): number {
  return parseInt(p.slice(1), 10);
}

export function priorityScale(precision: PriorityPrecision): FeaturePriority[] {
  return precision === 'fine' ? FINE_PRIORITIES : COARSE_PRIORITIES;
}

/**
 * The level a priority groups under: itself in fine mode; in coarse mode the
 * coarse level at or above it (P2 → P1, P4 → P3, P6 → P5, P8/P9 → P7).
 */
export function priorityBand(p: FeaturePriority, precision: PriorityPrecision): FeaturePriority {
  if (precision === 'fine') return p;
  const n = priorityNumber(p);
  let band: FeaturePriority = 'P1';
  for (const c of COARSE_PRIORITIES) if (priorityNumber(c) <= n) band = c;
  return band;
}

const criticalLabel = () => format(t({ ctx: 'feature priority' })`Critical`);
const highLabel = () => format(t({ ctx: 'feature priority' })`High`);
const mediumLabel = () => format(t({ ctx: 'feature priority' })`Medium`);
const lowLabel = () => format(t({ ctx: 'feature priority' })`Low`);

/**
 * The coarse levels' names (critical/high/medium/low/deferred). Each entry is
 * a getter, so the name is formatted in the current locale when it is read.
 */
export const PRIORITY_BAND_LABEL: Record<FeaturePriority, string> = {
  get P1() {
    return criticalLabel();
  },
  get P2() {
    return criticalLabel();
  },
  get P3() {
    return highLabel();
  },
  get P4() {
    return highLabel();
  },
  get P5() {
    return mediumLabel();
  },
  get P6() {
    return mediumLabel();
  },
  get P7() {
    return lowLabel();
  },
  get P8() {
    return lowLabel();
  },
  get P9() {
    return format(t({ ctx: 'feature priority' })`Backlog`);
  },
  get P10() {
    return format(t({ ctx: 'feature priority' })`Deferred`);
  },
};

/** One step along the precision's scale from `p` (negative: higher priority); clamped. */
export function stepPriority(
  p: FeaturePriority,
  steps: number,
  precision: PriorityPrecision,
): FeaturePriority {
  const scale = priorityScale(precision);
  const start = scale.indexOf(priorityBand(p, precision));
  const next = Math.max(0, Math.min(scale.length - 1, start + steps));
  return steps === 0 ? p : scale[next]!;
}

// =============================================================================
// Ordering: priority groups, dependency order within each
// =============================================================================

export interface PriorityGroup {
  band: FeaturePriority;
  label: string;
  features: FeatureEntry[];
}

/**
 * Feature-Catalog-WebUI.md § Sorting Behavior: features topologically sorted
 * by dependency order within priority groups, higher priority first. Within
 * a group a dependency comes before its dependent; ties go by name.
 */
export function orderFeatures(
  features: readonly FeatureEntry[],
  precision: PriorityPrecision,
): FeatureEntry[] {
  return priorityGroups(features, precision).flatMap(g => g.features);
}

export function priorityGroups(
  features: readonly FeatureEntry[],
  precision: PriorityPrecision,
): PriorityGroup[] {
  const groups = new Map<FeaturePriority, FeatureEntry[]>();
  for (const f of features) {
    const band = priorityBand(f.priority, precision);
    groups.set(band, [...(groups.get(band) ?? []), f]);
  }
  return [...groups.entries()]
    .sort(([a], [b]) => priorityNumber(a) - priorityNumber(b))
    .map(([band, members]) => ({
      band,
      label: PRIORITY_BAND_LABEL[band],
      features: topoSort(members),
    }));
}

function topoSort(features: readonly FeatureEntry[]): FeatureEntry[] {
  const byId = new Map(features.map(f => [f.id, f]));
  const sorted: FeatureEntry[] = [];
  const done = new Set<string>();
  const visiting = new Set<string>();
  const visit = (f: FeatureEntry) => {
    if (done.has(f.id) || visiting.has(f.id)) return;
    visiting.add(f.id);
    for (const dep of [...f.dependsOn].sort()) {
      const d = byId.get(dep);
      if (d) visit(d);
    }
    visiting.delete(f.id);
    done.add(f.id);
    sorted.push(f);
  };
  [...features]
    .sort((a, b) => priorityNumber(a.priority) - priorityNumber(b.priority) || cmp(a.name, b.name))
    .forEach(visit);
  return sorted;
}

const cmp = (a: string, b: string) => a.localeCompare(b, 'en', { numeric: true });

// =============================================================================
// The dependency graph
// =============================================================================

export interface GraphNode {
  id: string;
  /** 0 for a feature with no dependency in the catalog; else one past its deepest dependency. */
  layer: number;
  /** Position within the layer. */
  slot: number;
}

export interface FeatureGraph {
  nodes: GraphNode[];
  layers: string[][];
  /** `from` is the dependency, `to` the feature that needs it. */
  edges: { from: string; to: string }[];
}

/**
 * The layered layout of the dependency graph (Feature-Catalog-WebUI.md §
 * WebUI Integration: topological ordering with lane assignment): a feature's
 * layer is its longest dependency chain; within a layer features sit near the
 * mean slot of what they depend on, then by priority. A cycle (invalid, see
 * `catalogProblems`) is cut where it closes.
 */
export function layoutGraph(features: readonly FeatureEntry[]): FeatureGraph {
  const byId = new Map(features.map(f => [f.id, f]));
  const layerOf = new Map<string, number>();
  const visiting = new Set<string>();
  const layer = (f: FeatureEntry): number => {
    const known = layerOf.get(f.id);
    if (known !== undefined) return known;
    if (visiting.has(f.id)) return 0;
    visiting.add(f.id);
    let l = 0;
    for (const dep of f.dependsOn) {
      const d = byId.get(dep);
      if (d) l = Math.max(l, layer(d) + 1);
    }
    visiting.delete(f.id);
    layerOf.set(f.id, l);
    return l;
  };
  features.forEach(layer);
  const layers: string[][] = [];
  for (const f of features) (layers[layerOf.get(f.id)!] ??= []).push(f.id);
  const slotOf = new Map<string, number>();
  layers.forEach((ids, li) => {
    const key = (id: string) => {
      const f = byId.get(id)!;
      const parents = f.dependsOn
        .map(d => slotOf.get(d))
        .filter((s): s is number => s !== undefined);
      const bary = parents.length ? parents.reduce((a, b) => a + b, 0) / parents.length : -1;
      return { bary, p: priorityNumber(f.priority), name: f.name };
    };
    const keyed = ids.map(id => ({ id, k: key(id) }));
    keyed.sort((a, b) =>
      li === 0
        ? a.k.p - b.k.p || cmp(a.k.name, b.k.name)
        : a.k.bary - b.k.bary || a.k.p - b.k.p || cmp(a.k.name, b.k.name),
    );
    layers[li] = keyed.map(x => x.id);
    layers[li]!.forEach((id, slot) => slotOf.set(id, slot));
  });
  const nodes = features.map(f => ({
    id: f.id,
    layer: layerOf.get(f.id)!,
    slot: slotOf.get(f.id)!,
  }));
  const edges = features.flatMap(f =>
    f.dependsOn.filter(d => byId.has(d)).map(d => ({ from: d, to: f.id })),
  );
  return { nodes, layers, edges };
}

/** Everything `id` depends on, transitively (the graph's upstream highlight). */
export function upstreamOf(features: readonly FeatureEntry[], id: string): Set<string> {
  const byId = new Map(features.map(f => [f.id, f]));
  const out = new Set<string>();
  const walk = (x: string) => {
    for (const d of byId.get(x)?.dependsOn ?? []) {
      if (!out.has(d) && byId.has(d)) {
        out.add(d);
        walk(d);
      }
    }
  };
  walk(id);
  return out;
}

/** Everything that depends on `id`, transitively. */
export function downstreamOf(features: readonly FeatureEntry[], id: string): Set<string> {
  const out = new Set<string>();
  let grew = true;
  while (grew) {
    grew = false;
    for (const f of features) {
      if (out.has(f.id)) continue;
      if (f.dependsOn.some(d => d === id || out.has(d))) {
        out.add(f.id);
        grew = true;
      }
    }
  }
  return out;
}

/** The features that name `id` in `:depends_on:` (direct only). */
export function dependentsOf(features: readonly FeatureEntry[], id: string): FeatureEntry[] {
  return features.filter(f => f.dependsOn.includes(id));
}

// =============================================================================
// Problems the operator should see (Feature-Catalog.md § Dependency Rules)
// =============================================================================

export type CatalogProblem =
  | { kind: 'missing_dependency'; feature: string; dependency: string }
  | { kind: 'cycle'; features: string[] }
  | { kind: 'priority_inversion'; feature: string; dependency: string };

/**
 * A dependency that names no file, a cycle, and a priority inversion (a
 * feature that depends on a lower-priority one: the dependency must be built
 * first, so one of the two priorities is wrong).
 */
export function catalogProblems(features: readonly FeatureEntry[]): CatalogProblem[] {
  const byId = new Map(features.map(f => [f.id, f]));
  const out: CatalogProblem[] = [];
  for (const f of features) {
    for (const d of f.dependsOn) {
      const dep = byId.get(d);
      if (!dep) out.push({ kind: 'missing_dependency', feature: f.id, dependency: d });
      else if (
        priorityNumber(dep.priority) > priorityNumber(f.priority) &&
        dep.status !== 'completed'
      ) {
        out.push({ kind: 'priority_inversion', feature: f.id, dependency: d });
      }
    }
  }
  const state = new Map<string, 'visiting' | 'done'>();
  const stack: string[] = [];
  const seen = new Set<string>();
  const visit = (id: string) => {
    state.set(id, 'visiting');
    stack.push(id);
    for (const d of byId.get(id)?.dependsOn ?? []) {
      if (!byId.has(d)) continue;
      if (state.get(d) === 'visiting') {
        const cycle = stack.slice(stack.indexOf(d));
        const key = [...cycle].sort().join(' ');
        if (!seen.has(key)) {
          seen.add(key);
          out.push({ kind: 'cycle', features: cycle });
        }
      } else if (!state.has(d)) visit(d);
    }
    stack.pop();
    state.set(id, 'done');
  };
  for (const f of features) if (!state.has(f.id)) visit(f.id);
  return out;
}

// =============================================================================
// Milestones (Feature-Catalog-WebUI.md § Planning Phase Integration)
// =============================================================================

export interface MilestoneGroup {
  /** The `:milestone:` id; `null` for the unassigned features. */
  milestone: string | null;
  features: FeatureEntry[];
  /** Per feature: the dependencies assigned to a later milestone or to none. */
  lateDependencies: Map<string, { dependency: string; milestone: string | null }[]>;
}

/**
 * The features by `:milestone:` (natural order, unassigned last), each
 * flagging a dependency the plan does not satisfy first: "a milestone should
 * contain features whose dependencies are satisfied by prior milestones".
 */
export function milestoneGroups(
  features: readonly FeatureEntry[],
  precision: PriorityPrecision = 'fine',
): MilestoneGroup[] {
  const byId = new Map(features.map(f => [f.id, f]));
  const ids = [...new Set(features.map(f => f.milestone).filter((m): m is string => !!m))].sort(
    cmp,
  );
  const rank = new Map(ids.map((m, i) => [m, i]));
  const keys: (string | null)[] = [...ids];
  if (features.some(f => !f.milestone)) keys.push(null);
  return keys.map(milestone => {
    const members = orderFeatures(
      features.filter(f => (f.milestone ?? null) === milestone),
      precision,
    );
    const late = new Map<string, { dependency: string; milestone: string | null }[]>();
    if (milestone !== null) {
      for (const f of members) {
        const bad = f.dependsOn
          .map(d => byId.get(d))
          .filter((d): d is FeatureEntry => !!d && d.status !== 'completed')
          .filter(d => !d.milestone || rank.get(d.milestone)! > rank.get(milestone)!)
          .map(d => ({ dependency: d.id, milestone: d.milestone ?? null }));
        if (bad.length) late.set(f.id, bad);
      }
    }
    return { milestone, features: members, lateDependencies: late };
  });
}

// =============================================================================
// What the session changed (specs/Specialized-Spec-Renderers.md § Changes)
// =============================================================================

export type FeatureField =
  | 'name'
  | 'status'
  | 'priority'
  | 'complexity'
  | 'origin'
  | 'milestone'
  | 'estimatedEffort'
  | 'description'
  | 'dependsOn'
  | 'acceptanceCriteria'
  | 'technical'
  | 'notes';

export interface FieldChange {
  field: FeatureField;
  before?: string;
  after?: string;
  /** For the list fields: the items added and removed. */
  added?: string[];
  removed?: string[];
}

export type FeatureChange =
  | { kind: 'added' }
  | { kind: 'removed'; before: FeatureEntry }
  | { kind: 'modified'; fields: FieldChange[] }
  /** Edited, but the catalog before the change is unknown (no diff to undo). */
  | { kind: 'edited' };

const SCALAR_FIELDS: FeatureField[] = [
  'name',
  'status',
  'priority',
  'complexity',
  'origin',
  'milestone',
  'estimatedEffort',
  'description',
  'technical',
  'notes',
];

/**
 * The semantic diff of a catalog: per feature id, added, removed, or the
 * fields that moved (a priority P5 → P2, a dependency added, a criterion
 * reworded). `before` undefined: every feature of `changedIds` is `edited`.
 */
export function diffCatalog(
  before: readonly FeatureEntry[] | undefined,
  after: readonly FeatureEntry[],
  changedIds?: ReadonlySet<string>,
): Map<string, FeatureChange> {
  const out = new Map<string, FeatureChange>();
  if (!before) {
    for (const id of changedIds ?? []) out.set(id, { kind: 'edited' });
    return out;
  }
  const old = new Map(before.map(f => [f.id, f]));
  for (const f of after) {
    const b = old.get(f.id);
    if (!b) {
      out.set(f.id, { kind: 'added' });
      continue;
    }
    const fields: FieldChange[] = [];
    for (const field of SCALAR_FIELDS) {
      const x = (b as unknown as Record<string, unknown>)[field] as string | undefined;
      const y = (f as unknown as Record<string, unknown>)[field] as string | undefined;
      if ((x ?? '') !== (y ?? '')) {
        fields.push({
          field,
          ...(x !== undefined ? { before: x } : {}),
          ...(y !== undefined ? { after: y } : {}),
        });
      }
    }
    const lists: [FeatureField, string[], string[]][] = [
      ['dependsOn', b.dependsOn, f.dependsOn],
      [
        'acceptanceCriteria',
        (b.acceptanceCriteria ?? []).map(c => c.text),
        (f.acceptanceCriteria ?? []).map(c => c.text),
      ],
    ];
    for (const [field, x, y] of lists) {
      const added = y.filter(v => !x.includes(v));
      const removed = x.filter(v => !y.includes(v));
      if (added.length || removed.length) fields.push({ field, added, removed });
    }
    if (fields.length) out.set(f.id, { kind: 'modified', fields });
  }
  for (const b of before)
    if (!after.some(f => f.id === b.id)) out.set(b.id, { kind: 'removed', before: b });
  return out;
}

export interface CatalogChangeSummary {
  added: number;
  removed: number;
  modified: number;
  reprioritized: number;
}

export function summarizeChanges(
  changes: ReadonlyMap<string, FeatureChange>,
): CatalogChangeSummary {
  const s = { added: 0, removed: 0, modified: 0, reprioritized: 0 };
  for (const c of changes.values()) {
    if (c.kind === 'added') s.added++;
    else if (c.kind === 'removed') s.removed++;
    else {
      s.modified++;
      if (c.kind === 'modified' && c.fields.some(f => f.field === 'priority')) s.reprioritized++;
    }
  }
  return s;
}

/** "3 added · 2 changed (1 re-prioritised) · 1 removed"; empty when nothing changed. */
export function changeSummaryText(s: CatalogChangeSummary): string {
  const { added, modified, reprioritized, removed } = s;
  return [
    added
      ? format(
          tn(
            '{$added} added',
            '{$added} added',
            { added },
            {
              comment: 'added: features added to the catalog (one item of a · separated summary).',
            },
          ),
        )
      : '',
    modified
      ? reprioritized
        ? format(
            tn(
              '{$modified} changed ({$reprioritized} re-prioritised)',
              '{$modified} changed ({$reprioritized} re-prioritised)',
              { modified, reprioritized },
              {
                comment:
                  'modified: features changed in the catalog; reprioritized: how many of them changed priority.',
              },
            ),
          )
        : format(
            tn(
              '{$modified} changed',
              '{$modified} changed',
              { modified },
              {
                comment:
                  'modified: features changed in the catalog (one item of a · separated summary).',
              },
            ),
          )
      : '',
    removed
      ? format(
          tn(
            '{$removed} removed',
            '{$removed} removed',
            { removed },
            {
              comment:
                'removed: features removed from the catalog (one item of a · separated summary).',
            },
          ),
        )
      : '',
  ]
    .filter(Boolean)
    .join(' · ');
}

// =============================================================================
// Statistics
// =============================================================================

export interface FeatureCatalogStats {
  total: number;
  byStatus: Record<FeatureStatus, number>;
  /** Count of features at P1-P3 (high priority) */
  highPriorityCount: number;
  completionPercent: number;
  dependencyCount: number;
  /** Features the developer stated (`:origin: developer`, authoritative). */
  developerCount: number;
}

export function computeFeatureCatalogStats(features: readonly FeatureEntry[]): FeatureCatalogStats {
  const byStatus: Record<FeatureStatus, number> = {
    proposed: 0,
    approved: 0,
    in_progress: 0,
    completed: 0,
    deferred: 0,
  };
  let dependencyCount = 0;
  let highPriorityCount = 0;
  let developerCount = 0;
  for (const f of features) {
    byStatus[f.status]++;
    dependencyCount += f.dependsOn.length;
    if (priorityNumber(f.priority) <= 3) highPriorityCount++;
    if (f.origin === 'developer') developerCount++;
  }
  const nonDeferred = features.filter(f => f.status !== 'deferred').length;
  return {
    total: features.length,
    byStatus,
    highPriorityCount,
    completionPercent: nonDeferred > 0 ? Math.round((byStatus.completed / nonDeferred) * 100) : 0,
    dependencyCount,
    developerCount,
  };
}

// =============================================================================
// Filtering
// =============================================================================

/** Whether every word of `query` is in the feature's id, name, description or milestone. */
export function featureMatches(f: FeatureEntry, query: string): boolean {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return true;
  const hay = [f.id, f.name, f.description, f.milestone ?? '', f.status].join(' ').toLowerCase();
  return words.every(w => hay.includes(w));
}

// =============================================================================
// The operator's edits: UI actions written to the file
// (specs/UI-Actions-On-Session-Files.md, SSR-AREQ10)
// =============================================================================

/** The drawer properties the catalog edits in place. */
export type FeatureEditField = 'priority' | 'status';

/**
 * Where one edit stands (UIA-AREQ10): in flight, applied by the session's
 * holder, refused because the file moved on (or was overwritten after), not
 * applied because the holder could not be reached (or the outcome is
 * unknown), or refused for good.
 */
export type FeatureEditState = 'saving' | 'saved' | 'conflict' | 'not_saved' | 'refused';

export interface FeatureFieldEdit {
  featureId: string;
  field: FeatureEditField;
  /** The value the operator changed (what the file held as they saw it). */
  from: string;
  /** The value the operator set. */
  to: string;
  state: FeatureEditState;
  /** `conflict`: the value the file holds now (`null`: the property or feature is gone). */
  current?: string | null;
  /** Why, in words, for `conflict`, `not_saved` and `refused`. */
  message?: string;
}

/** The key of one feature field's edit. */
export function featureEditKey(featureId: string, field: FeatureEditField): string {
  return `${featureId}:${field}`;
}

const isPriority = (v: string | null | undefined): v is FeaturePriority =>
  !!v && (FINE_PRIORITIES as string[]).includes(v);
const isStatus = (v: string | null | undefined): v is FeatureStatus =>
  !!v && (FEATURE_STATUSES as readonly string[]).includes(v);

/**
 * The value a field shows under its edit: the new value while it is saving or
 * saved, the file's current value on a conflict, the value as written
 * otherwise (a not-saved edit changed nothing).
 */
export function shownFieldValue(edit: FeatureFieldEdit | undefined, written: string): string {
  if (!edit) return written;
  if (edit.state === 'saving' || edit.state === 'saved') return edit.to;
  if (edit.state === 'conflict' && edit.current) return edit.current;
  return written;
}

/** The features as shown: each field under its edit (what the list and graph show). */
export function withFieldEdits(
  features: readonly FeatureEntry[],
  edits: Readonly<Record<string, FeatureFieldEdit>>,
): FeatureEntry[] {
  return features.map(f => {
    const priority = shownFieldValue(edits[featureEditKey(f.id, 'priority')], f.priority);
    const status = shownFieldValue(edits[featureEditKey(f.id, 'status')], f.status);
    if (priority === f.priority && status === f.status) return f;
    return {
      ...f,
      ...(isPriority(priority) ? { priority } : {}),
      ...(isStatus(status) ? { status } : {}),
    };
  });
}

const DRAWER_PROPERTY = /^(\s*):([A-Za-z_][\w-]*):(\s*)(.*?)\s*$/;

/** The `* Feature` heading's `:PROPERTIES:` drawer: its first and `:END:` line indexes. */
function featureDrawer(lines: readonly string[]): { open: number; end: number } | undefined {
  const heading = lines.findIndex(l => /^\*\s+Feature\s*$/.test(l));
  if (heading < 0) return undefined;
  for (let i = heading + 1; i < lines.length; i++) {
    const line = lines[i]!;
    if (/^\*+\s/.test(line)) return undefined;
    if (/^\s*:PROPERTIES:\s*$/i.test(line)) {
      for (let j = i + 1; j < lines.length; j++) {
        if (/^\s*:END:\s*$/i.test(lines[j]!)) return { open: i, end: j };
        if (/^\*+\s/.test(lines[j]!)) return undefined;
      }
      return undefined;
    }
    if (line.trim() !== '') return undefined;
  }
  return undefined;
}

/**
 * A property of a feature file's `* Feature` drawer: its value, `null` when
 * the drawer lacks it, `undefined` when the file has no such drawer.
 */
export function readFeatureProperty(text: string, key: string): string | null | undefined {
  const lines = text.split('\n');
  const drawer = featureDrawer(lines);
  if (!drawer) return undefined;
  for (let i = drawer.open + 1; i < drawer.end; i++) {
    const m = DRAWER_PROPERTY.exec(lines[i]!);
    if (m && m[2]!.toLowerCase() === key.toLowerCase()) return m[4] ?? '';
  }
  return null;
}

/**
 * The structural edit of `feature.set` (specs/UI-Actions-On-Session-Files.md
 * § The actions): in the `* Feature` drawer, the property's value replaced
 * (its indentation and the spacing after the key kept), a missing property
 * inserted before `:END:` with the drawer's indentation, `null` removing it.
 * Every other byte is kept. `undefined` when the file has no Feature drawer.
 * The holder applies the same edit; these rules' tests are its reference.
 */
export function setFeatureProperty(
  text: string,
  key: string,
  value: string | null,
): string | undefined {
  const lines = text.split('\n');
  const drawer = featureDrawer(lines);
  if (!drawer) return undefined;
  for (let i = drawer.open + 1; i < drawer.end; i++) {
    const line = lines[i]!;
    const m = DRAWER_PROPERTY.exec(line);
    if (!m || m[2]!.toLowerCase() !== key.toLowerCase()) continue;
    if (value === null) {
      lines.splice(i, 1);
    } else {
      // The original key's spelling and the spacing after it (at least one space).
      lines[i] = `${m[1]}:${m[2]}:${m[3] || ' '}${value}`;
    }
    return lines.join('\n');
  }
  if (value === null) return text;
  const indent = /^(\s*)/.exec(lines[drawer.end]!)?.[1] ?? '';
  lines.splice(drawer.end, 0, `${indent}:${key}: ${value}`);
  return lines.join('\n');
}

/**
 * One operator comment on a feature, staged until sent
 * (specs/Specialized-Spec-Renderers.md SSR-AREQ16): on the whole feature, on
 * one acceptance criterion, or on text selected in the feature.
 */
export interface FeatureComment {
  id: string;
  featureId: string;
  /** What the comment is about: the whole feature, a criterion, or a selection. */
  on: 'feature' | 'criterion' | 'selection';
  /** The criterion's text or the selected text; null for the whole feature. */
  quote: string | null;
  text: string;
}

/** One comment as a line of the turn ("Regarding …", the AREQ comments' phrasing). */
export function featureCommentLine(
  c: FeatureComment,
  f: Pick<FeatureEntry, 'id' | 'name'>,
): string {
  const quote = c.quote?.replace(/\s+/g, ' ').trim();
  const where =
    c.on === 'criterion' && quote
      ? `\`${f.id}\` (${f.name}), acceptance criterion "${quote}"`
      : quote
        ? `\`${f.id}\` (${f.name}), regarding "${quote}"`
        : `\`${f.id}\` (${f.name})`;
  return `- On ${where}: ${c.text.trim().replace(/\s*\n\s*/g, ' ')}`;
}

/**
 * The operator turn that carries a catalog's staged comments to the Manager,
 * as one turn (specs/Specialized-Spec-Renderers.md SSR-AREQ16). Comments are
 * operator messages, not UI actions: priorities and statuses are written to
 * the files when set (UIA-AREQ9) and are not in the turn. Empty when no
 * comment is staged.
 */
export function catalogReviewMessage(input: {
  catalogDir: string;
  features: readonly FeatureEntry[];
  comments?: readonly FeatureComment[];
}): string {
  const byId = new Map(input.features.map(f => [f.id, f]));
  const notes = (input.comments ?? [])
    .filter(c => c.text.trim() !== '')
    .map(c =>
      featureCommentLine(c, byId.get(c.featureId) ?? { id: c.featureId, name: c.featureId }),
    );
  if (notes.length === 0) return '';
  return [
    `Review of the feature catalog \`${input.catalogDir}/\`:`,
    '',
    'Comments:',
    '',
    ...notes,
  ].join('\n');
}
