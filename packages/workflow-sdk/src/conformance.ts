/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What a GENERATED artifact has to be before anything is allowed to depend on
 * it.
 *
 * `ah research` and `ah spec` wrote whatever a provider answered with, straight
 * to disk, with no structural check of any kind — so the first reader of a
 * generated suite was also its first validator. This module is the missing
 * definition, and it is deliberately written before the tests that assert it:
 * a validator nobody can state the contract of is a validator that accepts
 * everything, which reads as protection while giving none.
 *
 * TWO SEVERITIES, and the line between them is not a matter of taste:
 *
 *  - `error` — a downstream consumer BRANCHES on this. An out-of-vocabulary
 *    `:priority:` is compared against other priorities by `consolidateSweep`;
 *    an `:origin:` outside `developer|agent` decides whether a requirement is
 *    binding; a spec document with no headings is not a document any
 *    refinement round can address. These refuse.
 *  - `warning` — this degrades presentation, not meaning. Every length in
 *    `ah-lib/specs/Feature-Catalog.md` §"Size Guidelines" is here: a 300-character
 *    description makes a table column ugly, it does not make the feature
 *    unreadable. Refusing a usable answer over one is the failure mode M30
 *    named — turning a good answer with one long field into a missing provider.
 *
 * The format definitions these rules encode are not invented here. They are
 * `ah-lib/specs/Feature-Catalog.md` (the catalog) and the four generation
 * templates in `ah-lib/workflows/` (the spec documents), and the rules below
 * cite the clause they come from so the two cannot drift silently.
 */

/** How seriously a conformance rule was broken. See the module docs. */
export type ConformanceSeverity = 'error' | 'warning';

/** One broken conformance rule. */
export interface ConformanceIssue {
  /** The artifact the issue is in (a file name), when there is more than one. */
  readonly file?: string;
  /** A stable, greppable rule id, e.g. `spec/no-sections`. */
  readonly rule: string;
  readonly severity: ConformanceSeverity;
  readonly message: string;
}

/** The subset that refuses. */
export function conformanceErrors(issues: readonly ConformanceIssue[]): ConformanceIssue[] {
  return issues.filter(issue => issue.severity === 'error');
}

/** Render issues for a console, most severe first. */
export function formatConformanceIssues(issues: readonly ConformanceIssue[]): string {
  const order = (issue: ConformanceIssue) => (issue.severity === 'error' ? 0 : 1);
  return [...issues]
    .sort((a, b) => order(a) - order(b))
    .map(
      issue =>
        `  - [${issue.severity}] ${issue.file ? `${issue.file}: ` : ''}${issue.rule} — ${issue.message}`,
    )
    .join('\n');
}

// =============================================================================
// Generated specification documents
// =============================================================================

/**
 * The headings a generated document must carry, per document.
 *
 * These are NOT invented: each list is the load-bearing subset of the numbered
 * sections that document's own template in `ah-lib/workflows/` asks the model
 * to produce. `required` is the part of the document that is the document — an
 * API contract with no endpoints is not an API contract — and `expected` is the
 * rest of the template's ask, reported as a warning because a model that
 * folded "Pagination" into "Endpoints" has still answered.
 *
 * Matching is by keyword against heading TEXT, case- and punctuation-
 * insensitive, so `## 3. Endpoints`, `## Endpoints` and `## API Endpoints` all
 * satisfy `endpoint`. A stricter match would be asserting a model's formatting
 * habits rather than the document's content.
 */
export interface SpecDocumentRules {
  /** Keywords, at least one heading each, or the document is refused. */
  readonly required: readonly string[];
  /** Keywords whose absence is reported but does not refuse. */
  readonly expected: readonly string[];
}

export const SPEC_DOCUMENT_RULES: Readonly<Record<string, SpecDocumentRules>> = {
  // `spec-generation.md`: one combined document covering requirements,
  // architecture and API contracts. All three are numbered sections there.
  'Spec.md': {
    required: ['requirement', 'architecture', 'api'],
    expected: ['data model', 'technology stack'],
  },
  // `spec-prd.md` §1-7.
  'PRD.md': {
    required: ['overview', 'requirement'],
    expected: ['persona', 'user stor', 'non-functional', 'constraint', 'success metric'],
  },
  // `spec-architecture.md` §1-8.
  'Architecture.md': {
    required: ['overview', 'component'],
    expected: ['data model', 'technology stack', 'design decision', 'security', 'deployment'],
  },
  // `spec-api.md` §1-7.
  'API.md': {
    required: ['overview', 'endpoint'],
    expected: ['authentication', 'error', 'rate limit', 'pagination'],
  },
};

/**
 * The floor below which a "document" is an answer, not a document.
 *
 * Set at 120 non-whitespace characters because that is comfortably under any
 * real section of any of the four templates and comfortably over every way a
 * provider says no — a refusal, an empty string, a bare heading, a one-line
 * apology. It is a floor, not a target: everything above it is judged by the
 * structural rules, not by length.
 */
export const SPEC_MIN_BODY_CHARS = 120;

/** Heading text, normalised for keyword matching. */
function headings(content: string): string[] {
  const found: string[] = [];
  let fenced = false;
  for (const line of content.split(/\r?\n/)) {
    if (line.trimStart().startsWith('```')) {
      fenced = !fenced;
      continue;
    }
    if (fenced) continue;
    const match = /^\s{0,3}(#{1,6})\s+(.*\S)\s*$/.exec(line);
    if (match) found.push(match[2]);
  }
  return found;
}

/** Levels of the headings present, in order. */
function headingLevels(content: string): number[] {
  const levels: number[] = [];
  let fenced = false;
  for (const line of content.split(/\r?\n/)) {
    if (line.trimStart().startsWith('```')) {
      fenced = !fenced;
      continue;
    }
    if (fenced) continue;
    const match = /^\s{0,3}(#{1,6})\s+\S/.exec(line);
    if (match) levels.push(match[1].length);
  }
  return levels;
}

/** Lower-cased, punctuation-flattened text for keyword matching. */
function normalise(text: string): string {
  return text.toLowerCase().replace(/[^a-z0-9]+/g, ' ');
}

/** Lines that open or close a fenced block. */
function fenceLines(content: string): number {
  return content.split(/\r?\n/).filter(line => line.trimStart().startsWith('```')).length;
}

/**
 * Is this whole answer one fenced block?
 *
 * A model asked for "a markdown document" routinely returns the document inside
 * a fence. Written verbatim, that file renders as one code block and every
 * downstream heading scan sees nothing — which is the same defect
 * `stripCodeFences` exists for on the plan side, unhandled on the spec side.
 */
function wholeDocumentFenced(content: string): boolean {
  const lines = content.split(/\r?\n/).filter(line => line.trim().length > 0);
  if (lines.length < 2) return false;
  return (
    lines[0].trimStart().startsWith('```') && lines[lines.length - 1].trimStart().startsWith('```')
  );
}

/**
 * Validate one generated specification document.
 *
 * `file` selects the per-document rules; a name with no entry in
 * `SPEC_DOCUMENT_RULES` is still held to every universal rule, which is the
 * right default — a document nobody wrote rules for is not exempt from being a
 * document.
 */
export function validateGeneratedSpec(file: string, content: string): ConformanceIssue[] {
  const issues: ConformanceIssue[] = [];
  const add = (rule: string, severity: ConformanceSeverity, message: string) =>
    issues.push({ file, rule, severity, message });

  const body = content.replace(/\r\n/g, '\n');
  const dense = body.replace(/\s+/g, '');

  if (dense.length < SPEC_MIN_BODY_CHARS) {
    add(
      'spec/empty',
      'error',
      `only ${dense.length} non-whitespace characters; a generated document must be at ` +
        `least ${SPEC_MIN_BODY_CHARS}. This is what a provider refusal, a truncated stream ` +
        'or an empty answer looks like on disk.',
    );
    // Everything below reads structure, and there is none. Reporting six more
    // consequences of "the provider said nothing" helps no one.
    return issues;
  }

  if (wholeDocumentFenced(body)) {
    add(
      'spec/whole-document-fenced',
      'error',
      'the entire answer is wrapped in a ``` fence, so the file renders as one code block ' +
        'and no reader — human or tool — sees its headings.',
    );
  }

  if (fenceLines(body) % 2 !== 0) {
    add(
      'spec/unbalanced-fence',
      'error',
      'an odd number of ``` fence lines: the answer was truncated mid-block, or a fence ' +
        'was never closed.',
    );
  }

  const placeholder = /\{\{\s*[A-Z][A-Z0-9_]*\s*\}\}/.exec(body);
  if (placeholder) {
    add(
      'spec/unrendered-template',
      'error',
      `contains the unsubstituted template placeholder \`${placeholder[0]}\` — the prompt ` +
        'was echoed rather than answered, or a template slot was never filled.',
    );
  }

  const levels = headingLevels(body);
  if (!levels.includes(1)) {
    add(
      'spec/no-title',
      'error',
      'no top-level `# ` heading: a specification document has to say what it is.',
    );
  }
  if (!levels.some(level => level >= 2)) {
    add(
      'spec/no-sections',
      'error',
      'no `## ` section headings: an unstructured blob cannot be reviewed section by ' +
        'section, which is what every refinement round does to it.',
    );
  }

  const rules = SPEC_DOCUMENT_RULES[file];
  if (rules) {
    const text = headings(body).map(normalise);
    const missing = (keyword: string) =>
      !text.some(heading => heading.includes(normalise(keyword)));
    for (const keyword of rules.required) {
      if (missing(keyword)) {
        add(
          'spec/missing-section',
          'error',
          `no heading covers '${keyword}', which \`${templateFor(file)}\` asks for as a ` +
            'numbered section. Without it the document is missing the part that makes it ' +
            `a ${file}.`,
        );
      }
    }
    for (const keyword of rules.expected) {
      if (missing(keyword)) {
        add(
          'spec/thin-section',
          'warning',
          `no heading covers '${keyword}', which \`${templateFor(file)}\` asks for.`,
        );
      }
    }
  }

  return issues;
}

/** The ah-lib template a document is generated from, for error messages. */
function templateFor(file: string): string {
  switch (file) {
    case 'Spec.md':
      return 'ah-lib/workflows/spec-generation.md';
    case 'PRD.md':
      return 'ah-lib/workflows/spec-prd.md';
    case 'Architecture.md':
      return 'ah-lib/workflows/spec-architecture.md';
    case 'API.md':
      return 'ah-lib/workflows/spec-api.md';
    default:
      return 'its generation template';
  }
}

/**
 * Refuse a generated document that does not conform.
 *
 * Throws with every issue listed — errors and warnings both, because an author
 * repairing one wants to see the other.
 */
export function assertGeneratedSpec(file: string, content: string): void {
  const issues = validateGeneratedSpec(file, content);
  const errors = conformanceErrors(issues);
  if (errors.length === 0) return;
  throw new Error(
    `The generated ${file} does not conform to the specification format:\n` +
      `${formatConformanceIssues(issues)}\n\n` +
      'Refused rather than written: a non-conforming document that reaches disk becomes ' +
      "the next command's input, and the pipeline has no second reader.",
  );
}

// =============================================================================
// Feature catalogs
// =============================================================================

/**
 * The catalog vocabularies, from `ah-lib/specs/Feature-Catalog.md`.
 *
 * These are the fields `FEATURE_CATALOG_SCHEMA` declares but deliberately does
 * NOT constrain: the schema is permissive on purpose (M30 — a stricter one
 * turns a usable answer into a missing provider), so the vocabulary check has
 * to happen where the catalog is written rather than where it is asked for.
 * The two are the same format described twice otherwise; keeping the schema
 * permissive and the WRITTEN artifact strict is what lets a provider answer
 * `"complexity": "large"` without taking the sweep down, and still stops
 * `:complexity: large` from reaching a planner that has no such value.
 */
export const FEATURE_STATUSES = [
  'proposed',
  'approved',
  'in_progress',
  'completed',
  'deferred',
] as const;
export const FEATURE_ORIGINS = ['developer', 'agent'] as const;
export const FEATURE_COMPLEXITIES = ['trivial', 'low', 'medium', 'high', 'very_high'] as const;
/** `P1` (highest) through `P10`. Note there is no `P0`. */
export const FEATURE_PRIORITY_RE = /^P([1-9]|10)$/;

/** §"Size Guidelines" — every one of these is a warning. See the module docs. */
export const FEATURE_MAX_TITLE_CHARS = 50;
export const FEATURE_MAX_DESCRIPTION_CHARS = 280;
export const FEATURE_MAX_CRITERION_CHARS = 120;
export const FEATURE_MIN_CRITERIA = 5;
export const FEATURE_MAX_CRITERIA = 10;

/** The generated index, which is not a feature file and is not checked as one. */
export const FEATURE_INDEX_FILE = 'Feature-Index.org';

/** One `.org` file from a catalog directory. */
export interface CatalogFile {
  /** File name including the `.org` extension. */
  readonly name: string;
  readonly content: string;
}

/** Read a `:key:` out of the first PROPERTIES drawer. */
function drawerValue(content: string, key: string): string | undefined {
  const lines = content.split(/\r?\n/);
  let inDrawer = false;
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed === ':PROPERTIES:') {
      inDrawer = true;
      continue;
    }
    if (trimmed === ':END:') {
      if (inDrawer) break;
      continue;
    }
    if (!inDrawer) continue;
    if (trimmed.startsWith(`:${key}:`)) {
      const value = trimmed.slice(key.length + 2).trim();
      return value.length > 0 ? value : '';
    }
  }
  return undefined;
}

/** The `#+TITLE:` value. */
function orgTitle(content: string): string | undefined {
  for (const line of content.split(/\r?\n/)) {
    const trimmed = line.trimStart();
    if (/^#\+title:/i.test(trimmed)) {
      const value = trimmed.slice(trimmed.indexOf(':') + 1).trim();
      if (value.length > 0) return value;
    }
  }
  return undefined;
}

/** The paragraph between the drawer's `:END:` and the next heading. */
function orgDescription(content: string): string {
  const end = content.indexOf(':END:');
  if (end < 0) return '';
  const after = content.slice(end + ':END:'.length);
  const stop = after.indexOf('\n*');
  return (stop < 0 ? after : after.slice(0, stop)).trim();
}

/** Checklist items under a named heading. */
function checklistUnder(content: string, heading: string): string[] {
  const lines = content.split(/\r?\n/);
  const start = lines.findIndex(line => line.trim().toLowerCase() === `* ${heading}`.toLowerCase());
  if (start < 0) return [];
  const items: string[] = [];
  for (const line of lines.slice(start + 1)) {
    if (/^\*\s/.test(line)) break;
    const match = /^\s*[-+*]\s*\[[ xX-]\]\s*(.*\S)\s*$/.exec(line);
    if (match) items.push(match[1]);
  }
  return items;
}

/**
 * Validate one feature file against `ah-lib/specs/Feature-Catalog.md`.
 *
 * Everything the format spec states as a VOCABULARY is an error; everything it
 * states as a size guideline is a warning.
 */
export function validateFeatureFile(name: string, content: string): ConformanceIssue[] {
  const issues: ConformanceIssue[] = [];
  const add = (rule: string, severity: ConformanceSeverity, message: string) =>
    issues.push({ file: name, rule, severity, message });

  const title = orgTitle(content);
  if (!title) {
    add('feature/no-title', 'error', 'no `#+TITLE:` line; the feature has no name.');
  } else if (title.length > FEATURE_MAX_TITLE_CHARS) {
    add(
      'feature/long-title',
      'warning',
      `title is ${title.length} characters; §"Size Guidelines" caps it at ` +
        `${FEATURE_MAX_TITLE_CHARS} so it fits one table column.`,
    );
  }

  if (!/^\*\s+Feature\s*$/m.test(content)) {
    add('feature/no-feature-section', 'error', 'no `* Feature` section.');
  }
  if (!content.includes(':PROPERTIES:') || !content.includes(':END:')) {
    add(
      'feature/no-properties',
      'error',
      'no `:PROPERTIES:` … `:END:` drawer, so the feature carries no status, priority, ' +
        'complexity or provenance at all.',
    );
    // Every field check below reads that drawer.
    return issues;
  }

  const status = drawerValue(content, 'status');
  if (status === undefined) {
    add('feature/no-status', 'error', 'the drawer has no `:status:`.');
  } else if (!(FEATURE_STATUSES as readonly string[]).includes(status)) {
    add(
      'feature/status-vocabulary',
      'error',
      `\`:status: ${status}\` is outside the lifecycle §"Status Lifecycle" defines ` +
        `(${FEATURE_STATUSES.join(' | ')}).`,
    );
  }

  const origin = drawerValue(content, 'origin');
  if (origin === undefined) {
    add(
      'feature/no-origin',
      'error',
      'the drawer has no `:origin:`. Provenance decides whether this feature is binding ' +
        'on every later refinement round; a missing one is not a default, it is an unanswered ' +
        'question.',
    );
  } else if (!(FEATURE_ORIGINS as readonly string[]).includes(origin)) {
    add(
      'feature/origin-vocabulary',
      'error',
      `\`:origin: ${origin}\` is neither \`developer\` nor \`agent\`, so nothing downstream ` +
        'can tell whether this requirement is authoritative.',
    );
  }

  const priority = drawerValue(content, 'priority');
  if (priority === undefined) {
    add('feature/no-priority', 'error', 'the drawer has no `:priority:`.');
  } else if (!FEATURE_PRIORITY_RE.test(priority)) {
    add(
      'feature/priority-vocabulary',
      'error',
      `\`:priority: ${priority}\` is outside P1–P10 (§"Priority Levels"; there is no P0). ` +
        '`consolidateSweep` ranks priorities against each other and `ah plan` orders ' +
        'milestones by them, so an unrankable value is silently sorted last.',
    );
  }

  const complexity = drawerValue(content, 'complexity');
  if (complexity === undefined) {
    add('feature/no-complexity', 'error', 'the drawer has no `:complexity:`.');
  } else if (!(FEATURE_COMPLEXITIES as readonly string[]).includes(complexity)) {
    add(
      'feature/complexity-vocabulary',
      'error',
      `\`:complexity: ${complexity}\` is outside ${FEATURE_COMPLEXITIES.join(' | ')}. ` +
        'The consolidation carries the LARGEST contested estimate, which it cannot do for ' +
        'a value it has no order for.',
    );
  }

  const description = orgDescription(content);
  if (description.length === 0) {
    add(
      'feature/no-description',
      'error',
      'no description paragraph after the drawer: the catalog entry says what the feature ' +
        'is CALLED and nothing about what it is.',
    );
  } else if (description.length > FEATURE_MAX_DESCRIPTION_CHARS) {
    add(
      'feature/long-description',
      'warning',
      `description is ${description.length} characters; §"Size Guidelines" caps it at ` +
        `${FEATURE_MAX_DESCRIPTION_CHARS}.`,
    );
  }

  if (!/^\*\s+Acceptance Criteria\s*$/m.test(content)) {
    add(
      'feature/no-acceptance-criteria',
      'error',
      'no `* Acceptance Criteria` section. `ah plan` is told to carry these into milestone ' +
        'deliverables; a feature with none renegotiates its own scope.',
    );
  } else {
    const criteria = checklistUnder(content, 'Acceptance Criteria');
    // A WARNING, deliberately, and the line is the same one the module docs
    // draw. The section's PRESENCE is structural — the refinement campaign and
    // every reader navigate by it, and `ah plan` is told to carry what is under
    // it into milestone deliverables. How full it is is a COMPLETENESS
    // question, and completeness is exactly what `ah research refine` exists to
    // close: refusing a breadth pass for not yet being complete would refuse
    // the pass whose whole job is breadth.
    if (criteria.length === 0) {
      add(
        'feature/empty-acceptance-criteria',
        'warning',
        '`* Acceptance Criteria` is present but contains no `- [ ]` items; nothing in this ' +
          'feature is testable yet. `ah research refine` is the pass that closes this.',
      );
    } else if (criteria.length < FEATURE_MIN_CRITERIA || criteria.length > FEATURE_MAX_CRITERIA) {
      add(
        'feature/criteria-count',
        'warning',
        `${criteria.length} acceptance criteria; §"Size Guidelines" asks for ` +
          `${FEATURE_MIN_CRITERIA}–${FEATURE_MAX_CRITERIA}.`,
      );
    }
    for (const criterion of criteria) {
      if (criterion.length > FEATURE_MAX_CRITERION_CHARS) {
        add(
          'feature/long-criterion',
          'warning',
          `an acceptance criterion is ${criterion.length} characters; §"Size Guidelines" ` +
            `caps each at ${FEATURE_MAX_CRITERION_CHARS}.`,
        );
      }
    }
  }

  return issues;
}

/** `:depends_on:` basenames, per file. */
function dependencies(content: string): string[] {
  const raw = drawerValue(content, 'depends_on');
  if (!raw) return [];
  return raw
    .split(/\s+/)
    .map(value => value.trim())
    .filter(value => value.length > 0);
}

/**
 * Validate a whole catalog directory.
 *
 * Per-file conformance plus the two rules that only exist across files, both
 * from §"Dependency Rules": every `:depends_on:` names a file that is here, and
 * the dependency graph is acyclic. A dangling dependency is an error rather
 * than a warning because the graph is what `ah plan` orders milestones by —
 * an edge to nothing is an ordering constraint silently dropped.
 */
export function validateFeatureCatalog(files: readonly CatalogFile[]): ConformanceIssue[] {
  const issues: ConformanceIssue[] = [];
  const featureFiles = files.filter(file => file.name !== FEATURE_INDEX_FILE);

  if (!files.some(file => file.name === FEATURE_INDEX_FILE)) {
    issues.push({
      rule: 'catalog/no-index',
      severity: 'error',
      message:
        `the catalog has no ${FEATURE_INDEX_FILE}; it is the only place the discovery ` +
        'sweep — providers asked, providers absent, contradictions carried — is recorded.',
    });
  }

  if (featureFiles.length === 0) {
    issues.push({
      rule: 'catalog/empty',
      severity: 'error',
      message: 'the catalog contains no feature files.',
    });
    return issues;
  }

  for (const file of featureFiles) {
    issues.push(...validateFeatureFile(file.name, file.content));
  }

  const known = new Set(featureFiles.map(file => file.name.replace(/\.org$/, '')));
  const graph = new Map<string, string[]>();
  for (const file of featureFiles) {
    const basename = file.name.replace(/\.org$/, '');
    const deps = dependencies(file.content);
    graph.set(basename, deps);
    for (const dep of deps) {
      if (!known.has(dep)) {
        issues.push({
          file: file.name,
          rule: 'catalog/dangling-dependency',
          severity: 'error',
          message:
            `\`:depends_on: ${dep}\` names \`${dep}.org\`, which is not in this catalog ` +
            '(§"Dependency Rules"). The planner orders milestones by this graph, so an edge ' +
            'to nothing is an ordering constraint that quietly stopped applying.',
        });
      }
    }
  }

  for (const cycle of findCycles(graph)) {
    issues.push({
      file: `${cycle[0]}.org`,
      rule: 'catalog/dependency-cycle',
      severity: 'error',
      message:
        `circular dependency: ${cycle.join(' -> ')}. §"Dependency Rules" forbids cycles ` +
        'because no topological order exists, so no milestone ordering does either.',
    });
  }

  return issues;
}

/** Every distinct cycle reachable in the dependency graph, as node paths. */
function findCycles(graph: ReadonlyMap<string, readonly string[]>): string[][] {
  const cycles: string[][] = [];
  const seen = new Set<string>();
  const state = new Map<string, 'open' | 'closed'>();
  const stack: string[] = [];

  const visit = (node: string): void => {
    const current = state.get(node);
    if (current === 'closed') return;
    if (current === 'open') {
      const start = stack.indexOf(node);
      const cycle = [...stack.slice(start), node];
      const key = [...cycle].sort().join(' ');
      if (!seen.has(key)) {
        seen.add(key);
        cycles.push(cycle);
      }
      return;
    }
    state.set(node, 'open');
    stack.push(node);
    for (const next of graph.get(node) ?? []) {
      if (graph.has(next)) visit(next);
    }
    stack.pop();
    state.set(node, 'closed');
  };

  for (const node of [...graph.keys()].sort()) visit(node);
  return cycles;
}

/** Refuse a catalog that does not conform. */
export function assertFeatureCatalog(files: readonly CatalogFile[]): void {
  const issues = validateFeatureCatalog(files);
  const errors = conformanceErrors(issues);
  if (errors.length === 0) return;
  throw new Error(
    `The feature catalog does not conform to ah-lib/specs/Feature-Catalog.md:\n` +
      `${formatConformanceIssues(issues)}\n\n` +
      'The catalog has been written so it can be repaired, but the command fails: a catalog ' +
      'whose vocabularies are wrong is one `ah plan` will read and mis-order without saying so.',
  );
}
