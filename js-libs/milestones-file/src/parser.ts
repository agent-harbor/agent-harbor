/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Parser for org-mode milestone files.
 *
 * Parses .milestones.org files into structured data following the specification
 * in ah-lib/specs/Milestones-Files.md.
 *
 * This module does not parse Org. The `oq` CLI does (see `./oq.js`): an
 * `oq query` projection supplies the heading tree, drawers, list items,
 * description-record fields, tables and paragraphs, and `oq validate` against
 * `ah-lib/specs/milestones-file.schema.toml` — the schema `ah lint` evaluates
 * through `org-query` — decides whether the document is admitted at all (a
 * `#+TITLE`, an executable milestone section, and by default the `* Document`
 * and `* Introduction` prose sections). What stays here is Agent Harbor's
 * domain reading of that structure: milestone IDs, statuses, wiki-root
 * resolution, and the shape of `StatusFile`.
 *
 * The milestone-heading rule here (`MILESTONE_HEADLINE_RE`) is one half of a
 * contract; the other half is `is_milestone_id` in
 * `crates/ah-cli/src/milestone.rs`, and
 * `crates/ah-cli/tests/milestone_parser_conformance.rs` holds them together
 * over every plan in `milestones/`.
 *
 * @see ah-lib/specs/Milestones-Files.md § "Declarative Org-Document Schema & oq"
 * @see https://github.com/agent-harbor/oq — docs/contract.md, "Parsed document"
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import {
  oqQuery,
  oqValidate,
  resolveAhLibAsset,
  withTemporaryOrgFile,
  type OqDiagnostic,
  type OqOptions,
} from './oq.js';
import type {
  Deliverable,
  Milestone,
  MilestoneComplexity,
  MilestoneStatus,
  MilestoneWikiEntry,
  SourceFileEntry,
  StatusFile,
  VerificationEntry,
  VerificationStatus,
} from './types.js';
import { StatusFileParseError } from './types.js';

// =============================================================================
// The oq projection
// =============================================================================

/** The ah-lib asset that declares the milestone-file grammar. */
export const MILESTONES_SCHEMA_ASSET = 'specs/milestones-file.schema.toml';

/** A list item as oq reports it (`items[]` in oq's parsed document). */
interface OrgItem {
  /** `" "`, `"X"` (either `[x]` or `[X]`), `"-"`, or null without a checkbox. */
  checkbox: string | null;
  indent: number;
  line: number;
  /** The raw first line after the bullet and checkbox. */
  text: string;
  /** The item's own paragraphs, markup rendered, child lists excluded. */
  text_plain: string;
  /** The item read as a `name: value` description record (lowercase names). */
  fields: Record<string, string>;
}

/** A heading as projected by {@link DOCUMENT_PROJECTION}. */
interface OrgHeading {
  /**
   * The heading title as written. The raw title, not oq's `title_plain`: Org
   * emphasis rules make paths such as `GET /a/b/:id` render as italics, the
   * Rust reader keeps raw titles too, and a wiki index row's title cell is
   * raw text that a detail page's heading must equal.
   */
  title: string;
  /** Drawer properties, keys lowercased by oq. */
  properties: Record<string, string>;
  /** Every list item of the heading's own body, nested items included. */
  items: OrgItem[];
  /** Lines of the body's own paragraphs and table rows: a list cannot span them. */
  breaks: number[];
  /** The heading's own tables, each a list of rows of trimmed cells. */
  tables: string[][][];
  /** The heading's own paragraphs (`plain`, markup rendered, layout kept). */
  paragraphs: string[];
  children: OrgHeading[];
}

/** The document as projected by {@link DOCUMENT_PROJECTION}. */
interface OrgDocument {
  /** The `#+TITLE` keywords before the first heading, joined; null without one. */
  title: string | null;
  children: OrgHeading[];
}

/**
 * The jq program that projects oq's parsed document onto {@link OrgDocument}.
 *
 * Only the fields this module reads are emitted: oq's full document carries
 * byte offsets, raw content lines and a second `sections` view of the same
 * headings, which on the largest plans multiplies the JSON several times over.
 */
const DOCUMENT_PROJECTION = `
def heading: {
  title: .title,
  properties: .properties,
  items: [.items[] | {checkbox, indent, line, text, text_plain, fields}],
  breaks: ([.paragraphs[].line] + [.tables[][].line]),
  tables: [.tables[] | map(.cells)],
  paragraphs: [.paragraphs[].plain],
  children: [.children[] | heading]
};
{title: .title, children: [.children[] | heading]}
`;

/** One parsed Org file: the projection plus the schema's verdict on it. */
interface ParsedDocument {
  title: string;
  topLevelSections: OrgHeading[];
  diagnostics: OqDiagnostic[];
}

/**
 * Parse and validate one Org file through oq.
 *
 * Only the title is enforced here — every caller needs one, including the
 * split-page readers. The section rules are the caller's to apply
 * ({@link statusFileFromDocument}), because a detail page legitimately lacks
 * the sections a root plan must have.
 */
function parseOrgFile(orgFile: string, options: ParseStatusFileOptions): ParsedDocument {
  const oq: OqOptions = options.oqPath ? { oqPath: options.oqPath } : {};
  const schema = options.schemaPath ?? resolveAhLibAsset(MILESTONES_SCHEMA_ASSET);
  const { diagnostics } = oqValidate(schema, orgFile, oq);
  rejectOn(diagnostics, 'title.missing');

  const [document] = oqQuery(DOCUMENT_PROJECTION, orgFile, oq) as OrgDocument[];
  if (!document) {
    throw new StatusFileParseError(`oq produced no document for ${orgFile}`);
  }
  return {
    title: document.title ?? '',
    topLevelSections: document.children,
    diagnostics,
  };
}

function parseOrgText(content: string, options: ParseStatusFileOptions): ParsedDocument {
  return withTemporaryOrgFile(content, orgFile => parseOrgFile(orgFile, options));
}

async function parseOrgPath(
  filePath: string,
  options: ParseStatusFileOptions,
): Promise<ParsedDocument> {
  // Checking first gives a missing or unreadable file the filesystem's own
  // error (ENOENT, EACCES), as before oq was involved, instead of oq's exit-2
  // text. A directory passes this check and is oq's exit 2, an OqError.
  await fs.access(filePath, fs.constants.R_OK);
  return parseOrgFile(filePath, options);
}

/**
 * Throw the first error diagnostic of the given schema rule, as the schema
 * worded it: the schema, not this module, says what is structurally missing.
 */
function rejectOn(diagnostics: OqDiagnostic[], ruleId: string): void {
  const diagnostic = diagnostics.find(d => d.rule_id === ruleId && d.severity === 'error');
  if (diagnostic) {
    throw new StatusFileParseError(
      diagnostic.message,
      diagnostic.line ?? undefined,
      undefined,
      diagnostic.rule_id,
    );
  }
}

// =============================================================================
// Projection helpers
// =============================================================================

/** Finds a heading by its title, case-insensitively by default. */
function findSectionByHeadline(
  sections: OrgHeading[],
  headlineText: string,
  caseSensitive = false,
): OrgHeading | undefined {
  return sections.find(section =>
    caseSensitive
      ? section.title === headlineText
      : section.title.toLowerCase() === headlineText.toLowerCase(),
  );
}

/**
 * The top-level items of a heading's lists, in order.
 *
 * oq reports every item of the body, nested ones included, with its
 * indentation. An item is nested when an earlier item of the same list is
 * indented less; a list ends at a paragraph or table of the heading's own
 * body (oq does not report a list item's own prose as a heading paragraph).
 */
function topLevelItems(section: OrgHeading): OrgItem[] {
  const result: OrgItem[] = [];
  let listIndent: number | undefined;
  let previousLine = -1;
  for (const item of section.items) {
    const listBroken = section.breaks.some(line => line > previousLine && line < item.line);
    if (listIndent === undefined || listBroken || item.indent <= listIndent) {
      listIndent = item.indent;
      result.push(item);
    }
    previousLine = item.line;
  }
  return result;
}

/** Whether an item's checkbox is checked; undefined when it has none. */
function getCheckboxState(item: OrgItem): boolean | undefined {
  if (item.checkbox === null) return undefined;
  return item.checkbox === 'X';
}

/**
 * The text of an item: its own paragraphs with inline markup rendered (oq's
 * `text_plain`), continuation lines kept as written.
 */
function getListItemText(item: OrgItem): string {
  return item.text_plain.trim();
}

/**
 * The prose of a section (Introduction, Implementation Details): one line per
 * paragraph, a paragraph's physical lines joined with single spaces.
 */
function extractParagraphContent(section: OrgHeading): string {
  return section.paragraphs
    .map(paragraph =>
      paragraph
        .split(/\r?\n/)
        .map(line => line.trim())
        .filter(line => line.length > 0)
        .join(' '),
    )
    .join('\n')
    .trim();
}

/** Every table of a heading's body and of its descendants, in document order. */
function sectionTables(section: OrgHeading): string[][][] {
  return [...section.tables, ...section.children.flatMap(sectionTables)];
}

/**
 * Extracts org-mode link targets from a text value.
 * Handles links like [[file:path][name]] or [[path]].
 */
function parseOrgLinks(text: string): string[] {
  const links: string[] = [];
  const regex = /\[\[([^\]]+)\](?:\[([^\]]+)\])?\]/g;
  let match;

  while ((match = regex.exec(text)) !== null) {
    const target = match[1] ?? '';
    // Remove file: prefix if present
    const cleanTarget = target.replace(/^file:/, '');
    links.push(cleanTarget);
  }

  return links;
}

// =============================================================================
// Domain reading
// =============================================================================

/**
 * A milestone heading, `<ID>: <Name>`. The ID grammar is
 * `ah-lib/specs/Milestones-Files.md` § "Milestone ID Format" with lowercase
 * letters also allowed: zero or more `PREFIX-` segments (a letter, then
 * letters and digits), then a core with no `-` — either a letter followed by
 * letters, digits, `_` and `.` containing a digit (`M0`, `F.13`, `IP-M1`), or,
 * only after at least one prefix, a digit followed by the same characters
 * (`DEL-9`, `CXP-EVM-6`, `YH-3a`, `M-S0L-12`). Must stay identical to
 * `is_milestone_id` in `crates/ah-cli/src/milestone.rs`.
 */
const MILESTONE_HEADLINE_RE =
  /^((?:(?:[A-Za-z][A-Za-z0-9]*-)*[A-Za-z][A-Za-z0-9_.]*\d|(?:[A-Za-z][A-Za-z0-9]*-)+\d)[A-Za-z0-9_.]*):\s*(.+)$/;

function parseMilestoneHeading(headlineText: string): { id: string; name: string } | undefined {
  const match = headlineText.match(MILESTONE_HEADLINE_RE);
  if (!match) return undefined;
  const [, id, name] = match;
  if (!id || !name) return undefined;
  return { id, name: name.trim() };
}

function asMilestoneStatus(status: string | undefined): MilestoneStatus {
  const leading = (status ?? 'planned').trim().split(/\s+/)[0] ?? 'planned';
  return leading as MilestoneStatus;
}

function asMilestoneComplexity(complexity: string | undefined): MilestoneComplexity | undefined {
  const normalized = complexity?.trim().toLowerCase();
  switch (normalized) {
    case 'small':
    case 'medium':
    case 'large':
      return normalized;
    default:
      return undefined;
  }
}

function normalizeHeader(header: string): string {
  return header
    .trim()
    .toLowerCase()
    .replace(/[\s_-]+/g, ' ');
}

function optionalColumn(headers: Map<string, number>, name: string): number | undefined {
  return headers.get(normalizeHeader(name));
}

function extractPageTarget(rawPage: string): string {
  const linkedTarget = parseOrgLinks(rawPage)[0] ?? rawPage;
  return (
    linkedTarget
      .trim()
      .replace(/^file:/, '')
      .split('::')[0]
      ?.split('#')[0]
      ?.trim() ?? ''
  );
}

function resolveWikiPagePath(rootPath: string, rawPage: string): string {
  const target = extractPageTarget(rawPage);
  if (!target) {
    throw new StatusFileParseError('Milestone wiki entry has an empty page target');
  }
  if (/^[a-z][a-z0-9+.-]*:/i.test(target)) {
    throw new StatusFileParseError(`Unsupported milestone wiki page target: ${rawPage}`);
  }

  const rootDir = path.dirname(path.resolve(rootPath));
  const resolved = path.resolve(rootDir, target);
  const relative = path.relative(rootDir, resolved);
  if (relative.startsWith('..') || path.isAbsolute(relative)) {
    throw new StatusFileParseError(`Milestone wiki page escapes root directory: ${rawPage}`);
  }
  return resolved;
}

function extractOrgLinkLabel(text: string): string | undefined {
  return text.match(/\[\[[^\]]+\]\[([^\]]+)\]\]/)?.[1]?.trim();
}

function titleFromPageCell(id: string, rawPage: string): string {
  const label = extractOrgLinkLabel(rawPage);
  if (!label || label === id) return '';

  const parsed = parseMilestoneHeading(label);
  if (parsed?.id === id) {
    return parsed.name;
  }

  return label;
}

function normalizedDependencyList(value: string | undefined): string[] {
  const trimmed = (value ?? '').trim();
  if (!trimmed || /^none\.?$/i.test(trimmed)) return [];

  return trimmed
    .split(/[,\s]+/)
    .map(part => part.trim().replace(/\.$/, ''))
    .filter(part => part && !/^none$/i.test(part));
}

function parseMilestoneStubEntries(
  milestonesSection: OrgHeading | undefined,
  rootPath: string,
): MilestoneWikiEntry[] {
  if (!milestonesSection) return [];

  const entries: MilestoneWikiEntry[] = [];
  for (const milestoneSection of milestonesSection.children) {
    const parsed = parseMilestoneHeading(milestoneSection.title);
    if (!parsed) continue;

    const props = milestoneSection.properties;
    const page = props['milestone_file'] ?? '';
    if (!page) continue;

    entries.push({
      id: parsed.id,
      title: parsed.name,
      page,
      pagePath: resolveWikiPagePath(rootPath, page),
      ...(props['status'] ? { status: asMilestoneStatus(props['status']) } : {}),
      ...(props['depends_on'] !== undefined ? { dependsOn: props['depends_on'] } : {}),
    });
  }

  return entries;
}

function parseMilestoneTableEntries(
  rows: string[][],
  rootPath: string | undefined,
  context: string,
  required: boolean,
): MilestoneWikiEntry[] {
  if (rows.length === 0) return [];

  const headers = rows[0] ?? [];
  const headerIndex = new Map(headers.map((header, index) => [normalizeHeader(header), index]));
  const idIndex = optionalColumn(headerIndex, 'milestone');
  const pageIndex = optionalColumn(headerIndex, 'page');

  if (idIndex === undefined || pageIndex === undefined) {
    if (!required) return [];
    throw new StatusFileParseError(
      `${context} milestone tables must contain Milestone and Page columns`,
    );
  }

  const titleIndex = optionalColumn(headerIndex, 'title');
  const statusIndex = optionalColumn(headerIndex, 'status');
  const dependsIndex = optionalColumn(headerIndex, 'depends on');

  const entries: MilestoneWikiEntry[] = [];
  for (const row of rows.slice(1)) {
    const id = row[idIndex]?.trim() ?? '';
    if (!id) continue;

    const page = row[pageIndex]?.trim() ?? '';
    const title =
      titleIndex !== undefined ? (row[titleIndex]?.trim() ?? '') : titleFromPageCell(id, page);
    const status = statusIndex !== undefined ? row[statusIndex]?.trim() : undefined;
    const dependsOn = dependsIndex !== undefined ? row[dependsIndex]?.trim() : undefined;
    const entry: MilestoneWikiEntry = {
      id,
      page,
      pagePath: rootPath ? resolveWikiPagePath(rootPath, page) : '',
    };
    if (title) entry.title = title;
    if (status) entry.status = asMilestoneStatus(status);
    if (dependsOn !== undefined) entry.dependsOn = dependsOn;
    entries.push(entry);
  }

  return entries;
}

function parseMilestoneIndexEntries(
  indexSection: OrgHeading | undefined,
  rootPath: string | undefined,
): MilestoneWikiEntry[] {
  if (!indexSection) return [];

  const tables = sectionTables(indexSection);
  if (tables.length === 0) return [];

  return parseMilestoneTableEntries(tables[0] ?? [], rootPath, '* Milestone Index', true);
}

function parseMilestoneGroupEntries(
  groupsSection: OrgHeading | undefined,
  rootPath: string | undefined,
): MilestoneWikiEntry[] {
  if (!groupsSection) return [];

  return sectionTables(groupsSection).flatMap(rows =>
    parseMilestoneTableEntries(rows, rootPath, '* Milestone Groups', false),
  );
}

function milestoneEntriesAsStubs(entries: MilestoneWikiEntry[]): Milestone[] {
  return entries.map(entry => {
    const milestone: Milestone = {
      id: entry.id,
      name: entry.title ?? '',
      status: entry.status ?? 'planned',
      deliverables: [],
      verification: [],
      implementationDetails: '',
      keySourceFiles: [],
      outstandingTasks: [],
    };
    if (entry.dependsOn !== undefined) {
      milestone.dependsOn = entry.dependsOn;
    }
    return milestone;
  });
}

// =============================================================================
// Parser Implementation
// =============================================================================

/**
 * Options shared by {@link parseStatusFile} and {@link parseStatusFileFromPath}.
 */
export interface ParseStatusFileOptions {
  /**
   * Require the narrative sections `* Document` and `* Introduction`.
   *
   * Defaults to `true`, which is the right answer for anything that WRITES a
   * plan: a plan missing them is malformed and should be reported before it is
   * committed to. A consumer that only needs the milestones — an execution loop
   * deciding what to work on next — can set this to `false`, because refusing to
   * run over a missing prose heading enforces document structure from the wrong
   * place. Structure is `ah lint`'s job, and `ah milestone complete` runs it
   * before any milestone is closed, so nothing is skipped by relaxing it here.
   *
   * The milestones themselves are still parsed strictly, and a file with no
   * executable milestone section is still an error under either setting.
   */
  requireProseSections?: boolean;

  /**
   * The milestone-file schema to validate against. Defaults to
   * `specs/milestones-file.schema.toml` resolved through the ah-lib order
   * (`AH_LIB_OVERLAY_DIR`, then `AH_LIB_DIR`, then this checkout's `ah-lib/`).
   */
  schemaPath?: string;

  /** The `oq` executable; defaults to `AH_OQ_BIN`, then `oq` from `PATH`. */
  oqPath?: string;
}

/**
 * Parses milestone Org content into structured data.
 *
 * The text is written to a private temporary file for the duration of the
 * call, because the `oq` CLI reads files only.
 *
 * @param content - Raw content of the milestone file
 * @param options - See {@link ParseStatusFileOptions}
 * @returns Parsed milestone file structure
 * @throws StatusFileParseError if the schema rejects the document's structure
 *   (its `ruleId` names the schema rule) or a domain rule fails
 * @throws OqNotFoundError if the `oq` CLI cannot be found
 *
 * @example
 * ```typescript
 * const content = await fs.readFile('project.milestones.org', 'utf-8');
 * const statusFile = parseStatusFile(content);
 * console.log(statusFile.milestones);
 * ```
 */
export function parseStatusFile(content: string, options: ParseStatusFileOptions = {}): StatusFile {
  return statusFileFromDocument(parseOrgText(content, options), options);
}

/**
 * The body of {@link parseStatusFile}, split out so a caller that already has
 * the parsed document does not pay for a second parse of the same file.
 *
 * Admission follows the schema's verdict, in the order the previous parser
 * reported problems: the title (checked while parsing), then the executable
 * milestone section (`sections.execution`), then — unless relaxed — the prose
 * sections (`sections.required`).
 */
function statusFileFromDocument(
  parsed: ParsedDocument,
  options: ParseStatusFileOptions,
): StatusFile {
  const { title, topLevelSections, diagnostics } = parsed;
  rejectOn(diagnostics, 'sections.execution');
  if (options.requireProseSections ?? true) {
    rejectOn(diagnostics, 'sections.required');
  }

  const documentSection = findSectionByHeadline(topLevelSections, 'Document');
  const introductionSection = findSectionByHeadline(topLevelSections, 'Introduction');
  const milestoneContentSection = findSectionByHeadline(topLevelSections, 'Milestone Content');
  const milestonesSection = findSectionByHeadline(topLevelSections, 'Milestones');
  const milestoneIndexSection = findSectionByHeadline(topLevelSections, 'Milestone Index');
  const milestoneGroupsSection = findSectionByHeadline(topLevelSections, 'Milestone Groups');

  const milestones = parseMilestonesForDocument(
    milestonesSection,
    milestoneContentSection,
    milestoneIndexSection,
    milestoneGroupsSection,
  );

  const document = documentSection
    ? parseDocumentSection(documentSection)
    : {
        nextSteps: '',
        lastUpdated: '',
        currentMilestone: milestones[0]?.id ?? '',
      };

  const introduction = introductionSection
    ? parseIntroductionSection(introductionSection)
    : {
        initiativeGoals: '',
        relatedSpecs: [],
        content: '',
      };

  // Find and parse optional References section
  const referencesSection = findSectionByHeadline(topLevelSections, 'References');

  const result: StatusFile = {
    title,
    document,
    introduction,
    milestones,
  };

  // Only add references if present (exactOptionalPropertyTypes requires this)
  if (referencesSection) {
    result.references = parseReferencesSection(referencesSection);
  }

  return result;
}

function parseMilestonesForDocument(
  milestonesSection: OrgHeading | undefined,
  milestoneContentSection: OrgHeading | undefined,
  milestoneIndexSection: OrgHeading | undefined,
  milestoneGroupsSection: OrgHeading | undefined,
): Milestone[] {
  if (milestonesSection) {
    const inlineMilestones = parseMilestonesSection(milestonesSection);
    if (inlineMilestones.length > 0) {
      return inlineMilestones;
    }
  }

  if (milestoneContentSection) {
    return parseMilestonesSection(milestoneContentSection);
  }

  if (milestoneIndexSection) {
    return milestoneEntriesAsStubs(parseMilestoneIndexEntries(milestoneIndexSection, undefined));
  }

  if (milestoneGroupsSection) {
    return milestoneEntriesAsStubs(parseMilestoneGroupEntries(milestoneGroupsSection, undefined));
  }

  // A `* Milestones` section that is PRESENT but carries no milestones is a
  // plan with nothing to do, not a malformed file — `specs/`
  // Platform-Commercial.milestones.org is exactly that, a redirect stub whose
  // section holds prose pointing at the submodule that now owns the content.
  // The Rust parser reads it as an empty list. A file with NO executable
  // section never reaches here: the schema's `sections.execution` rule has
  // already rejected it.
  //
  // Callers that need a NON-empty plan still get their error, from the place
  // that knows they need one: `ah implement` refuses an empty milestone list up
  // front (`crates/ah-cli/src/implement.rs`, asserted by
  // `plan_implement_e2e::plan_implement_rejects_empty_milestones`).
  return [];
}

/**
 * Parses the Document section.
 */
function parseDocumentSection(section: OrgHeading): StatusFile['document'] {
  const props = section.properties;
  return {
    nextSteps: props['next_steps'] ?? '',
    lastUpdated: props['last_updated'] ?? '',
    currentMilestone: props['current_milestone'] ?? '',
  };
}

/**
 * Parses the Introduction section.
 */
function parseIntroductionSection(section: OrgHeading): StatusFile['introduction'] {
  const props = section.properties;
  return {
    initiativeGoals: props['initiative_goals'] ?? '',
    // related_specs is a property value holding Org links.
    relatedSpecs: parseOrgLinks(props['related_specs'] ?? ''),
    content: extractParagraphContent(section),
  };
}

/**
 * Parses the Milestones section.
 */
function parseMilestonesSection(section: OrgHeading): Milestone[] {
  const milestones: Milestone[] = [];

  for (const milestoneSection of section.children) {
    const parsedHeading = parseMilestoneHeading(milestoneSection.title);
    if (!parsedHeading) continue;

    const props = milestoneSection.properties;

    let deliverables: Deliverable[] = [];
    let verification: VerificationEntry[] = [];
    let implementationDetails = '';
    let keySourceFiles: SourceFileEntry[] = [];
    let outstandingTasks: string[] = [];

    for (const subsection of milestoneSection.children) {
      switch (subsection.title.toLowerCase()) {
        case 'deliverables':
          deliverables = parseDeliverables(subsection);
          break;
        case 'verification':
          verification = parseVerification(subsection);
          break;
        case 'implementation details':
          implementationDetails = extractParagraphContent(subsection);
          break;
        case 'key source files':
          keySourceFiles = parseSourceFiles(subsection);
          break;
        case 'outstanding tasks':
          outstandingTasks = parseOutstandingTasks(subsection);
          break;
        // Unknown subsections are silently ignored
      }
    }

    const milestone: Milestone = {
      id: parsedHeading.id,
      name: parsedHeading.name,
      status: asMilestoneStatus(props['status']),
      deliverables,
      verification,
      implementationDetails,
      keySourceFiles,
      outstandingTasks,
    };
    if (props['depends_on']) {
      milestone.dependsOn = props['depends_on'];
    }
    const complexity = asMilestoneComplexity(props['complexity']);
    if (complexity !== undefined) {
      milestone.complexity = complexity;
    }
    milestones.push(milestone);
  }

  return milestones;
}

/**
 * Parses deliverables from a Deliverables subsection: every top-level item
 * that carries a checkbox.
 */
function parseDeliverables(section: OrgHeading): Deliverable[] {
  return topLevelItems(section).flatMap(item => {
    const completed = getCheckboxState(item);
    return completed === undefined ? [] : [deliverableFromText(getListItemText(item), completed)];
  });
}

/** The prefix of a deliverable row's `addressed:` line (Milestones-Files.md "Deliverable Rows"). */
const ADDRESSED_PREFIX = 'addressed:';

/**
 * A deliverable from its item's own text. The row's first `addressed:` line
 * (a continuation line, never the row's first line) is lifted out of the
 * description into `addressed`, so the description stays as the plan wrote
 * it and the writer can put the line back under the row. A second one stays
 * in the description, where the schema rule reports it.
 */
function deliverableFromText(text: string, completed: boolean): Deliverable {
  const lines = text.split('\n');
  const index = lines.findIndex(
    (line, position) => position > 0 && line.trim().startsWith(ADDRESSED_PREFIX),
  );
  if (index < 0) return { description: text, completed };
  const addressed = (lines[index] ?? '').trim().slice(ADDRESSED_PREFIX.length).trim();
  const description = lines
    .filter((_, position) => position !== index)
    .join('\n')
    .trim();
  return { description, completed, addressed };
}

/**
 * Parses verification entries from a Verification subsection.
 *
 * Each entry is a list item written as a `key: value` record; oq reads the
 * record (`fields`, keys lowercased, continuation lines kept). An item with
 * no `test_name` is not an entry.
 */
function parseVerification(section: OrgHeading): VerificationEntry[] {
  return topLevelItems(section).flatMap(item => {
    const entry = verificationEntryFromFields(item.fields);
    return entry ? [entry] : [];
  });
}

/**
 * The value of the first present key among a field and its aliases, as
 * written (markup is kept: a test name or path must stay greppable).
 */
function field(fields: Record<string, string>, ...keys: string[]): string | undefined {
  for (const key of keys) {
    const value = fields[key];
    if (value !== undefined) return value.trim();
  }
  return undefined;
}

/**
 * A single-valued field (`test_name`, `status`, `file`): its first line only.
 * oq appends more-indented lines that follow a field to its value, which is
 * right for prose fields and wrong for an identifier followed by a remark.
 */
function firstLine(value: string | undefined): string | undefined {
  return value?.split(/\r?\n/)[0]?.trim();
}

/**
 * Builds a VerificationEntry from a description record, setting optional
 * fields only when present (exactOptionalPropertyTypes).
 */
function verificationEntryFromFields(fields: Record<string, string>): VerificationEntry | null {
  const testName = firstLine(field(fields, 'test_name'));
  if (!testName) return null;

  const entry: VerificationEntry = {
    testName,
    description: field(fields, 'description') ?? '',
    status: (firstLine(field(fields, 'status')) ?? 'pending') as VerificationStatus,
  };
  const optional: Array<[keyof VerificationEntry, string | undefined]> = [
    ['file', firstLine(field(fields, 'file'))],
    ['vacuityGuard', field(fields, 'vacuity_guard', 'anti_vacuity')],
    ['negativeControl', field(fields, 'negative_control', 'control_arm')],
    ['falsifyingMutation', field(fields, 'falsifying_mutation', 'mutation', 'falsifier')],
    ['allowedMocks', field(fields, 'allowed_mocks')],
  ];
  for (const [key, value] of optional) {
    if (value !== undefined) (entry as unknown as Record<string, string>)[key] = value;
  }
  return entry;
}

/**
 * Parses key source files from a Key Source Files subsection.
 * Format: - path/to/file - Description
 */
function parseSourceFiles(section: OrgHeading): SourceFileEntry[] {
  return topLevelItems(section).flatMap(item => {
    const fileMatch = getListItemText(item).match(/^([^\s-]+)\s+-\s+(.+)$/);
    if (!fileMatch) return [];
    const [, filePath, description] = fileMatch;
    return [{ path: filePath?.trim() ?? '', description: description?.trim() ?? '' }];
  });
}

/**
 * Parses outstanding tasks from an Outstanding Tasks subsection.
 * Only unchecked checkbox items are included.
 */
function parseOutstandingTasks(section: OrgHeading): string[] {
  return topLevelItems(section)
    .filter(item => getCheckboxState(item) === false)
    .map(getListItemText);
}

/**
 * Parses the References section: the link targets of its top-level items.
 */
function parseReferencesSection(section: OrgHeading): string[] {
  return topLevelItems(section).flatMap(item => parseOrgLinks(item.text));
}

/**
 * Parses a milestone file or split milestone directory from a path.
 *
 * The file is handed to `oq` in place; nothing is copied.
 *
 * @param filePath - Path to the milestone file or split milestone directory
 * @param options - See {@link ParseStatusFileOptions}
 * @returns Parsed milestone file structure
 *
 * @example
 * ```typescript
 * const statusFile = await parseStatusFileFromPath('./project.milestones.org');
 * ```
 */
export async function parseStatusFileFromPath(
  filePath: string,
  options: ParseStatusFileOptions = {},
): Promise<StatusFile> {
  const stat = await fs.stat(filePath);
  if (stat.isDirectory()) {
    return parseSplitMilestoneDirectory(filePath, options);
  }

  const parsed = await parseOrgPath(filePath, options);
  const statusFile = statusFileFromDocument(parsed, options);

  const rootPath = path.resolve(filePath);
  const { topLevelSections } = parsed;
  const milestonesSection = findSectionByHeadline(topLevelSections, 'Milestones');
  const milestoneIndexSection = findSectionByHeadline(topLevelSections, 'Milestone Index');
  const milestoneGroupsSection = findSectionByHeadline(topLevelSections, 'Milestone Groups');
  const stubEntries = parseMilestoneStubEntries(milestonesSection, rootPath);
  const wikiEntries =
    stubEntries.length > 0
      ? stubEntries
      : (() => {
          const indexEntries = parseMilestoneIndexEntries(milestoneIndexSection, rootPath);
          return indexEntries.length > 0
            ? indexEntries
            : parseMilestoneGroupEntries(milestoneGroupsSection, rootPath);
        })();

  if (wikiEntries.length === 0) {
    return statusFile;
  }

  const milestones: Milestone[] = [];
  for (const entry of wikiEntries) {
    const milestone = await parseMilestoneDetailPage(entry, options);
    milestones.push(milestone);
  }

  return {
    ...statusFile,
    milestones,
    wiki: {
      rootPath,
      rootKind: 'file',
      entries: wikiEntries,
    },
  };
}

async function parseSplitMilestoneDirectory(
  dirPath: string,
  options: ParseStatusFileOptions,
): Promise<StatusFile> {
  const rootPath = path.resolve(dirPath);
  const pagePaths = await collectMilestonePagePaths(rootPath);
  const entries: MilestoneWikiEntry[] = [];

  for (const pagePath of pagePaths) {
    const entry = await parseSplitMilestoneDirectoryEntry(rootPath, pagePath, options);
    if (entry) {
      entries.push(entry);
    }
  }

  if (entries.length === 0) {
    throw new StatusFileParseError(
      `No split milestone pages with milestone_order found in ${rootPath}`,
    );
  }

  entries.sort((left, right) => {
    const order = (left.order ?? 0) - (right.order ?? 0);
    return order === 0 ? left.id.localeCompare(right.id) : order;
  });

  assertUniqueWikiEntries(entries, rootPath);

  const milestones: Milestone[] = [];
  for (const entry of entries) {
    milestones.push(await parseMilestoneDetailPage(entry, options));
  }

  const currentMilestone =
    milestones.find(m => ['in_progress', 'partially_completed', 'planned', ''].includes(m.status))
      ?.id ??
    milestones[0]?.id ??
    '';

  return {
    title: path.basename(rootPath),
    document: {
      nextSteps: '',
      lastUpdated: '',
      currentMilestone,
    },
    introduction: {
      initiativeGoals: '',
      relatedSpecs: [],
      content: '',
    },
    milestones,
    wiki: {
      rootPath,
      rootKind: 'directory',
      entries,
    },
  };
}

async function collectMilestonePagePaths(dirPath: string): Promise<string[]> {
  const entries = await fs.readdir(dirPath, { withFileTypes: true });
  const paths: string[] = [];

  for (const entry of entries) {
    if (entry.name.startsWith('.')) continue;
    const entryPath = path.join(dirPath, entry.name);
    if (entry.isDirectory()) {
      paths.push(...(await collectMilestonePagePaths(entryPath)));
    } else if (entry.isFile() && entry.name.endsWith('.milestones.org')) {
      paths.push(entryPath);
    }
  }

  return paths.sort();
}

async function parseSplitMilestoneDirectoryEntry(
  rootPath: string,
  pagePath: string,
  options: ParseStatusFileOptions,
): Promise<MilestoneWikiEntry | undefined> {
  const { topLevelSections } = await parseOrgPath(pagePath, options);
  const metadataSection =
    findSectionByHeadline(topLevelSections, 'Split Milestone Page') ??
    findSectionByHeadline(topLevelSections, 'Milestone Page') ??
    findSectionByHeadline(topLevelSections, 'Document');

  if (!metadataSection) return undefined;
  const props = metadataSection.properties;
  const id = props['milestone_id']?.trim();
  const orderRaw = props['milestone_order']?.trim();
  if (!id || !orderRaw) return undefined;

  if (!/^\d+$/.test(orderRaw)) {
    throw new StatusFileParseError(`Invalid milestone_order ${orderRaw} in ${pagePath}`);
  }
  const order = Number.parseInt(orderRaw, 10);

  const relativePage = path.relative(rootPath, pagePath);
  return {
    id,
    page: relativePage,
    pagePath,
    order,
  };
}

function assertUniqueWikiEntries(entries: MilestoneWikiEntry[], rootPath: string): void {
  const seenIds = new Map<string, string>();
  const seenOrders = new Map<number, string>();

  for (const entry of entries) {
    const previousIdPath = seenIds.get(entry.id);
    if (previousIdPath) {
      throw new StatusFileParseError(
        `Duplicate milestone_id ${entry.id} in ${previousIdPath} and ${entry.pagePath}`,
      );
    }
    seenIds.set(entry.id, entry.pagePath);

    if (entry.order !== undefined) {
      const previousOrderPath = seenOrders.get(entry.order);
      if (previousOrderPath) {
        throw new StatusFileParseError(
          `Duplicate milestone_order ${entry.order} in ${previousOrderPath} and ${entry.pagePath}`,
        );
      }
      seenOrders.set(entry.order, entry.pagePath);
    }
  }

  if (entries.length === 0) {
    throw new StatusFileParseError(`No milestone entries found in ${rootPath}`);
  }
}

async function parseMilestoneDetailPage(
  entry: MilestoneWikiEntry,
  options: ParseStatusFileOptions,
): Promise<Milestone> {
  const { topLevelSections } = await parseOrgPath(entry.pagePath, options);
  const contentSection = findSectionByHeadline(topLevelSections, 'Milestone Content');
  const milestonesSection = findSectionByHeadline(topLevelSections, 'Milestones');
  const parsedMilestones = contentSection
    ? parseMilestonesSection(contentSection)
    : milestonesSection
      ? parseMilestonesSection(milestonesSection)
      : [];

  const matching = parsedMilestones.filter(m => m.id === entry.id);
  if (matching.length !== 1) {
    throw new StatusFileParseError(
      `Expected exactly one detail milestone ${entry.id} in ${entry.pagePath}, found ${matching.length}`,
    );
  }

  const milestone = matching[0];
  if (!milestone) {
    throw new StatusFileParseError(`Missing detail milestone ${entry.id} in ${entry.pagePath}`);
  }

  if (entry.title && entry.title !== milestone.name) {
    throw new StatusFileParseError(
      `Milestone ${entry.id} title mismatch: root has ${entry.title}, detail page has ${milestone.name}`,
    );
  }

  if (entry.status && milestone.status && entry.status !== milestone.status) {
    throw new StatusFileParseError(
      `Milestone ${entry.id} status mismatch: root has ${entry.status}, detail page has ${milestone.status}`,
    );
  }

  if (
    entry.dependsOn !== undefined &&
    normalizedDependencyList(entry.dependsOn).join('\0') !==
      normalizedDependencyList(milestone.dependsOn).join('\0')
  ) {
    throw new StatusFileParseError(
      `Milestone ${entry.id} depends_on mismatch: root has ${entry.dependsOn}, detail page has ${
        milestone.dependsOn ?? ''
      }`,
    );
  }

  return milestone;
}

// =============================================================================
// Utility Functions
// =============================================================================

/**
 * Gets the current milestone from a status file.
 *
 * @param statusFile - Parsed status file
 * @returns Current milestone or undefined if not found
 */
export function getCurrentMilestone(statusFile: StatusFile): Milestone | undefined {
  const currentId = statusFile.document.currentMilestone;
  return statusFile.milestones.find(m => m.id === currentId);
}

/**
 * Status values that mean "this milestone still has work to do". Anything not
 * in this set (notably `completed`) is treated as done and skipped by
 * milestone selection. The empty string covers milestones with no explicit
 * `:status:` property.
 */
const INCOMPLETE_MILESTONE_STATUSES = ['in_progress', 'partially_completed', 'planned', ''];

/**
 * Returns true when a milestone still has outstanding work (i.e. its status is
 * not `completed` / not one of the terminal states).
 */
export function isMilestoneIncomplete(milestone: Milestone): boolean {
  return INCOMPLETE_MILESTONE_STATUSES.includes(milestone.status);
}

/**
 * Finds the first milestone (in file order) that still has outstanding work.
 *
 * This is the selection the loop driver should use to decide what to implement
 * next: the document's `:current_milestone:` pointer can be stale (e.g. it
 * still names an already-`completed` milestone), so relying on it verbatim
 * would waste an iteration re-implementing finished work. Skipping to the first
 * incomplete milestone mirrors the selection already used by the wiki-split
 * parser path.
 *
 * @param statusFile - Parsed status file
 * @returns The first incomplete milestone, or undefined if all are complete
 */
export function findFirstIncompleteMilestone(statusFile: StatusFile): Milestone | undefined {
  return statusFile.milestones.find(isMilestoneIncomplete);
}

/**
 * Gets the next milestone after the current one.
 *
 * @param statusFile - Parsed status file
 * @returns Next milestone or undefined if at the end
 */
export function getNextMilestone(statusFile: StatusFile): Milestone | undefined {
  const currentId = statusFile.document.currentMilestone;
  const currentIndex = statusFile.milestones.findIndex(m => m.id === currentId);

  if (currentIndex === -1 || currentIndex >= statusFile.milestones.length - 1) {
    return undefined;
  }

  return statusFile.milestones[currentIndex + 1];
}

/**
 * Checks if all deliverables in a milestone are completed.
 *
 * @param milestone - Milestone to check
 * @returns true if all deliverables are completed
 */
export function areAllDeliverablesCompleted(milestone: Milestone): boolean {
  return milestone.deliverables.every(d => d.completed);
}

/**
 * Checks if all verification tests are passing.
 *
 * @param milestone - Milestone to check
 * @returns true if all tests are passing
 */
export function areAllTestsPassing(milestone: Milestone): boolean {
  return milestone.verification.every(v => v.status === 'passing');
}

/**
 * Determines if a milestone is ready for completion.
 *
 * A milestone is ready for completion when all deliverables are checked
 * and all verification tests are passing.
 *
 * @param milestone - Milestone to check
 * @returns true if the milestone can be marked as completed
 */
export function isMilestoneReady(milestone: Milestone): boolean {
  return areAllDeliverablesCompleted(milestone) && areAllTestsPassing(milestone);
}
