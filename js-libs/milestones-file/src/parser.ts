/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Parser for org-mode milestone files.
 *
 * Parses .milestones.org files into structured data following the specification
 * in specs/Public/Milestones-Files.md.
 *
 * Org content is turned into an AST by `./org-parse.js` — the `orga` grammar
 * driven by a stack-safe, chunk-at-a-time driver, because `orga`'s own driver
 * recurses once per token and overflows on any plan past ~95 KB. See that
 * module for the full account. This file walks the resulting AST to extract our
 * milestone file structure.
 *
 * The milestone-heading rule here (`MILESTONE_HEADLINE_RE`) is one half of a
 * contract; the other half is `is_milestone_id` in
 * `crates/ah-cli/src/milestone.rs`, and
 * `crates/ah-cli/tests/milestone_parser_conformance.rs` holds them together
 * over every plan in `specs/Public/`.
 *
 * @see specs/Public/Milestones-Files.md
 * @see https://github.com/orgapp/orgajs - orga parser documentation
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import { parse } from './org-parse.js';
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
// Orga AST Type Definitions
// =============================================================================
// These types describe the structure of nodes in orga's AST.
// They are not exported by orga, so we define them here based on observed behavior.

/**
 * Base interface for all orga AST nodes.
 */
interface OrgaNode {
  type: string;
  children?: OrgaNode[];
  position?: {
    start: { line: number; column: number; offset: number };
    end: { line: number; column: number; offset: number };
  };
}

/**
 * Document root node produced by orga.parse().
 */
interface OrgaDocument extends OrgaNode {
  type: 'document';
  properties: Record<string, string>;
  children: OrgaNode[];
}

/**
 * Section node representing content under a headline.
 */
interface OrgaSection extends OrgaNode {
  type: 'section';
  level: number;
  properties: Record<string, string>;
  children: OrgaNode[];
}

/**
 * Headline node containing the heading text.
 */
interface OrgaHeadline extends OrgaNode {
  type: 'headline';
  level: number;
  children: OrgaNode[];
}

/**
 * Text node containing raw text content.
 */
interface OrgaText extends OrgaNode {
  type: 'text';
  value: string;
}

/**
 * List node representing an unordered or ordered list.
 */
interface OrgaList extends OrgaNode {
  type: 'list';
  indent: number;
  ordered: boolean;
  children: OrgaNode[];
}

/**
 * List item node.
 */
interface OrgaListItem extends OrgaNode {
  type: 'list.item';
  indent: number;
  children: OrgaNode[];
}

/**
 * Checkbox marker in a list item.
 */
interface OrgaCheckbox extends OrgaNode {
  type: 'list.item.checkbox';
  checked: boolean;
}

/**
 * Link path node containing the href/path of a link.
 */
interface OrgaLinkPath extends OrgaNode {
  type: 'link.path';
  protocol?: string;
  value: string;
}

/**
 * Link node containing opening, path, text, and closing.
 */
interface OrgaLink extends OrgaNode {
  type: 'link';
  children: OrgaNode[];
}

/**
 * Paragraph node containing text and other inline elements.
 */
interface OrgaParagraph extends OrgaNode {
  type: 'paragraph';
  children: OrgaNode[];
}

// =============================================================================
// Type Guards
// =============================================================================

function isSection(node: OrgaNode): node is OrgaSection {
  return node.type === 'section';
}

function isHeadline(node: OrgaNode): node is OrgaHeadline {
  return node.type === 'headline';
}

function isText(node: OrgaNode): node is OrgaText {
  return node.type === 'text';
}

function isList(node: OrgaNode): node is OrgaList {
  return node.type === 'list';
}

function isListItem(node: OrgaNode): node is OrgaListItem {
  return node.type === 'list.item';
}

function isCheckbox(node: OrgaNode): node is OrgaCheckbox {
  return node.type === 'list.item.checkbox';
}

function isLinkPath(node: OrgaNode): node is OrgaLinkPath {
  return node.type === 'link.path';
}

function _isLink(node: OrgaNode): node is OrgaLink {
  return node.type === 'link';
}

function isParagraph(node: OrgaNode): node is OrgaParagraph {
  return node.type === 'paragraph';
}

// =============================================================================
// AST Helper Functions
// =============================================================================

/**
 * Gets the text content of a headline node.
 */
function getHeadlineText(headline: OrgaHeadline): string {
  const textParts: string[] = [];
  for (const child of headline.children ?? []) {
    if (isText(child)) {
      textParts.push(child.value);
    }
  }
  return textParts.join('').trim();
}

/**
 * Finds a child section with a specific headline text.
 */
function findSectionByHeadline(
  sections: OrgaNode[],
  headlineText: string,
  caseSensitive = false,
): OrgaSection | undefined {
  for (const node of sections) {
    if (isSection(node)) {
      const headline = node.children?.find(isHeadline);
      if (headline) {
        const text = getHeadlineText(headline);
        const matches = caseSensitive
          ? text === headlineText
          : text.toLowerCase() === headlineText.toLowerCase();
        if (matches) {
          return node;
        }
      }
    }
  }
  return undefined;
}

/**
 * Gets all section children of a node.
 */
function getSectionChildren(node: OrgaNode): OrgaSection[] {
  return (node.children ?? []).filter(isSection);
}

/**
 * Finds all lists in a node's children (non-recursive, just immediate content).
 */
function findLists(node: OrgaNode): OrgaList[] {
  const lists: OrgaList[] = [];
  for (const child of node.children ?? []) {
    if (isList(child)) {
      lists.push(child);
    }
  }
  return lists;
}

/**
 * Extracts all text content from a node recursively.
 */
function extractTextContent(node: OrgaNode): string {
  if (isText(node)) {
    return node.value;
  }
  if (!node.children) {
    return '';
  }
  return node.children
    .map(child => extractTextContent(child))
    .join('')
    .trim();
}

/**
 * Extracts text content from list item (excluding checkbox marker).
 */
function getListItemText(item: OrgaListItem): string {
  const textParts: string[] = [];
  for (const child of item.children ?? []) {
    if (isText(child)) {
      textParts.push(child.value);
    } else if (child.type === 'newline') {
      // Include newlines for multi-line content
      textParts.push('\n');
    }
  }
  return textParts.join('').trim();
}

/**
 * Checks if a list item has a checkbox and returns its state.
 * Returns undefined if no checkbox is present.
 */
function getCheckboxState(item: OrgaListItem): boolean | undefined {
  for (const child of item.children ?? []) {
    if (isCheckbox(child)) {
      return child.checked;
    }
  }
  return undefined;
}

/**
 * Extracts all paragraph content from a section (for implementation details, etc.).
 */
function extractParagraphContent(section: OrgaSection): string {
  const paragraphTexts: string[] = [];
  for (const child of section.children ?? []) {
    if (isParagraph(child)) {
      paragraphTexts.push(extractTextContent(child));
    }
  }
  return paragraphTexts.join('\n').trim();
}

/**
 * Extracts org-mode links from a text value.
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

const MILESTONE_HEADLINE_RE = /^((?:[A-Za-z]+-)?[A-Za-z][A-Za-z0-9_.]*\d[A-Za-z0-9_.]*):\s*(.+)$/;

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

function sectionRawContent(content: string, section: OrgaSection): string {
  const startLine = section.position?.start.line;
  const endLine = section.position?.end.line;
  if (typeof startLine === 'number' && typeof endLine === 'number') {
    return content
      .split(/\r?\n/)
      .slice(startLine - 1, endLine)
      .join('\n');
  }

  const start = section.position?.start.offset;
  const end = section.position?.end.offset;
  if (typeof start !== 'number' || typeof end !== 'number') {
    return '';
  }
  return content.slice(start, end);
}

function parseOrgTables(rawSection: string): string[][][] {
  const tables: string[][][] = [];
  let current: string[][] = [];

  for (const line of rawSection.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed.startsWith('|') || !trimmed.endsWith('|')) {
      if (current.length > 0) {
        tables.push(current);
        current = [];
      }
      continue;
    }

    if (/^\|[-+|\s]+\|$/.test(trimmed)) continue;

    current.push(
      trimmed
        .slice(1, -1)
        .split('|')
        .map(cell => cell.trim()),
    );
  }

  if (current.length > 0) {
    tables.push(current);
  }

  return tables;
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
  milestonesSection: OrgaSection | undefined,
  rootPath: string,
): MilestoneWikiEntry[] {
  if (!milestonesSection) return [];

  const entries: MilestoneWikiEntry[] = [];
  for (const milestoneSection of getSectionChildren(milestonesSection)) {
    const headline = milestoneSection.children?.find(isHeadline);
    if (!headline) continue;

    const parsed = parseMilestoneHeading(getHeadlineText(headline));
    if (!parsed) continue;

    const props = milestoneSection.properties ?? {};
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
  indexSection: OrgaSection | undefined,
  content: string,
  rootPath: string,
): MilestoneWikiEntry[] {
  if (!indexSection) return [];

  const tables = parseOrgTables(sectionRawContent(content, indexSection));
  if (tables.length === 0) return [];

  return parseMilestoneTableEntries(tables[0] ?? [], rootPath, '* Milestone Index', true);
}

function parseMilestoneGroupEntries(
  groupsSection: OrgaSection | undefined,
  content: string,
  rootPath: string,
): MilestoneWikiEntry[] {
  if (!groupsSection) return [];

  return parseOrgTables(sectionRawContent(content, groupsSection)).flatMap(rows =>
    parseMilestoneTableEntries(rows, rootPath, '* Milestone Groups', false),
  );
}

function parseMilestoneIndexAsStubs(indexSection: OrgaSection, content: string): Milestone[] {
  const tables = parseOrgTables(sectionRawContent(content, indexSection));
  if (tables.length === 0) return [];
  return milestoneEntriesAsStubs(
    parseMilestoneTableEntries(tables[0] ?? [], undefined, '* Milestone Index', true),
  );
}

function parseMilestoneGroupsAsStubs(groupsSection: OrgaSection, content: string): Milestone[] {
  return milestoneEntriesAsStubs(
    parseOrgTables(sectionRawContent(content, groupsSection)).flatMap(rows =>
      parseMilestoneTableEntries(rows, undefined, '* Milestone Groups', false),
    ),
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

/**
 * Extracts link paths from a node and its children recursively.
 */
function extractLinkPaths(node: OrgaNode): string[] {
  const paths: string[] = [];

  if (isLinkPath(node)) {
    paths.push(node.value);
  }

  if (node.children) {
    for (const child of node.children) {
      paths.push(...extractLinkPaths(child));
    }
  }

  return paths;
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
   * `* Milestones` section is still an error under either setting.
   */
  requireProseSections?: boolean;
}

/**
 * Parses milestone Org content into structured data.
 *
 * @param content - Raw content of the milestone file
 * @param options - See {@link ParseStatusFileOptions}
 * @returns Parsed milestone file structure
 * @throws StatusFileParseError if parsing fails
 *
 * @example
 * ```typescript
 * const content = await fs.readFile('project.milestones.org', 'utf-8');
 * const statusFile = parseStatusFile(content);
 * console.log(statusFile.milestones);
 * ```
 */
export function parseStatusFile(content: string, options: ParseStatusFileOptions = {}): StatusFile {
  return statusFileFromDocument(content, parseDocument(content), options);
}

/**
 * The body of {@link parseStatusFile}, split out so a caller that already has
 * the document AST does not pay for a second parse of the same text.
 *
 * That mattered once the parser started being handed real campaign files:
 * `parseStatusFileFromPath` used to call `parseDocument` twice, which on a
 * 450 KB plan is seconds of duplicated work for an identical result.
 */
function statusFileFromDocument(
  content: string,
  parsed: ParsedDocument,
  options: ParseStatusFileOptions,
): StatusFile {
  const { title, topLevelSections } = parsed;
  const documentSection = findSectionByHeadline(topLevelSections, 'Document');
  const introductionSection = findSectionByHeadline(topLevelSections, 'Introduction');
  const milestoneContentSection = findSectionByHeadline(topLevelSections, 'Milestone Content');
  const milestonesSection = findSectionByHeadline(topLevelSections, 'Milestones');
  const milestoneIndexSection = findSectionByHeadline(topLevelSections, 'Milestone Index');
  const milestoneGroupsSection = findSectionByHeadline(topLevelSections, 'Milestone Groups');

  const milestones = parseMilestonesForDocument(
    content,
    milestonesSection,
    milestoneContentSection,
    milestoneIndexSection,
    milestoneGroupsSection,
  );

  const requireProseSections = options.requireProseSections ?? true;
  if (requireProseSections && !documentSection && !milestoneContentSection) {
    throw new StatusFileParseError('Missing * Document section');
  }
  if (requireProseSections && !introductionSection && !milestoneContentSection) {
    throw new StatusFileParseError('Missing * Introduction section');
  }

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
  let references: string[] | undefined;
  if (referencesSection) {
    references = parseReferencesSection(referencesSection);
  }

  const result: StatusFile = {
    title,
    document,
    introduction,
    milestones,
  };

  // Only add references if present (exactOptionalPropertyTypes requires this)
  if (references !== undefined) {
    result.references = references;
  }

  return result;
}

interface ParsedDocument {
  ast: OrgaDocument;
  title: string;
  topLevelSections: OrgaSection[];
}

function parseDocument(content: string): ParsedDocument {
  const ast = parse(sanitizeOrgForParser(content)) as OrgaDocument;
  const title = ast.properties?.['title'] ?? '';
  if (!title) {
    throw new StatusFileParseError('Missing #+TITLE header', 1);
  }
  return {
    ast,
    title,
    topLevelSections: getSectionChildren(ast),
  };
}

function sanitizeOrgForParser(content: string): string {
  let relevantListSectionLevel: number | undefined;
  const preserveLineNumbers =
    /^\*+\s+Milestone Index\s*$/m.test(content) || /^\*+\s+Milestone Groups\s*$/m.test(content);
  const listContentSections = new Set([
    'deliverables',
    'verification',
    'key source files',
    'outstanding tasks',
    'references',
  ]);

  return content
    .split(/\r?\n/)
    .map(line => {
      const heading = line.match(/^(\*+)\s+(.+?)\s*$/);
      if (heading) {
        const level = heading[1]?.length ?? 0;
        const headingText = heading[2]?.trim().toLowerCase() ?? '';
        if (listContentSections.has(headingText)) {
          relevantListSectionLevel = level;
        } else if (relevantListSectionLevel !== undefined && level <= relevantListSectionLevel) {
          relevantListSectionLevel = undefined;
        }
        return line;
      }

      if (isOrgTableLine(line)) {
        return preserveLineNumbers ? '' : undefined;
      }

      if (relevantListSectionLevel === undefined && /^\s*[-+]\s+/.test(line)) {
        return preserveLineNumbers ? '' : undefined;
      }

      return line;
    })
    .filter((line): line is string => line !== undefined)
    .join('\n');
}

function isOrgTableLine(line: string): boolean {
  const trimmed = line.trim();
  return trimmed.startsWith('|') && trimmed.endsWith('|');
}

function parseMilestonesForDocument(
  content: string,
  milestonesSection: OrgaSection | undefined,
  milestoneContentSection: OrgaSection | undefined,
  milestoneIndexSection: OrgaSection | undefined,
  milestoneGroupsSection: OrgaSection | undefined,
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
    return parseMilestoneIndexAsStubs(milestoneIndexSection, content);
  }

  if (milestoneGroupsSection) {
    return parseMilestoneGroupsAsStubs(milestoneGroupsSection, content);
  }

  // A `* Milestones` section that is PRESENT but carries no milestones is a
  // plan with nothing to do, not a malformed file — `specs/Public/`
  // Platform-Commercial.milestones.org is exactly that, a redirect stub whose
  // section holds prose pointing at the submodule that now owns the content.
  // The Rust parser reads it as an empty list; refusing it here was the two
  // parsers disagreeing about a file that ships in this repository, and the
  // message ("Missing * Milestones section") was false besides.
  //
  // Callers that need a NON-empty plan still get their error, from the place
  // that knows they need one: `ah implement` refuses an empty milestone list up
  // front (`crates/ah-cli/src/implement.rs`, asserted by
  // `plan_implement_e2e::plan_implement_rejects_empty_milestones`).
  if (milestonesSection || milestoneContentSection) {
    return [];
  }

  throw new StatusFileParseError('Missing * Milestones section');
}

/**
 * Parses the Document section.
 */
function parseDocumentSection(section: OrgaSection): StatusFile['document'] {
  const props = section.properties ?? {};
  return {
    nextSteps: props['next_steps'] ?? '',
    lastUpdated: props['last_updated'] ?? '',
    currentMilestone: props['current_milestone'] ?? '',
  };
}

/**
 * Parses the Introduction section.
 */
function parseIntroductionSection(section: OrgaSection): StatusFile['introduction'] {
  const props = section.properties ?? {};

  // Parse related_specs - it may be stored as raw text with links
  const relatedSpecsRaw = props['related_specs'] ?? '';
  const relatedSpecs = parseOrgLinks(relatedSpecsRaw);

  // Extract paragraph content
  const content = extractParagraphContent(section);

  return {
    initiativeGoals: props['initiative_goals'] ?? '',
    relatedSpecs,
    content,
  };
}

/**
 * Parses the Milestones section.
 */
function parseMilestonesSection(section: OrgaSection): Milestone[] {
  const milestones: Milestone[] = [];
  const milestoneSections = getSectionChildren(section);

  for (const milestoneSection of milestoneSections) {
    const headline = milestoneSection.children?.find(isHeadline);
    if (!headline) continue;

    const headlineText = getHeadlineText(headline);

    const parsedHeading = parseMilestoneHeading(headlineText);
    if (!parsedHeading) continue;

    const props = milestoneSection.properties ?? {};
    const status = asMilestoneStatus(props['status']);

    // Parse milestone subsections
    const subsections = getSectionChildren(milestoneSection);

    let deliverables: Deliverable[] = [];
    let verification: VerificationEntry[] = [];
    let implementationDetails = '';
    let keySourceFiles: SourceFileEntry[] = [];
    let outstandingTasks: string[] = [];

    for (const subsection of subsections) {
      const subHeadline = subsection.children?.find(isHeadline);
      if (!subHeadline) continue;

      const subsectionName = getHeadlineText(subHeadline).toLowerCase();

      switch (subsectionName) {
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
      status: status as Milestone['status'],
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
 * Parses deliverables from a Deliverables subsection.
 */
function parseDeliverables(section: OrgaSection): Deliverable[] {
  const deliverables: Deliverable[] = [];
  const lists = findLists(section);

  for (const list of lists) {
    for (const child of list.children ?? []) {
      if (isListItem(child)) {
        const checked = getCheckboxState(child);
        // Only include items that have checkboxes
        if (checked !== undefined) {
          const description = getListItemText(child);
          deliverables.push({
            description,
            completed: checked,
          });
        }
      }
    }
  }

  return deliverables;
}

/**
 * Creates a VerificationEntry handling the optional file field correctly
 * for exactOptionalPropertyTypes mode.
 */
function createVerificationEntry(
  testName: string,
  description: string,
  status: VerificationStatus,
  file: string | undefined,
  vacuityGuard?: string,
  negativeControl?: string,
  falsifyingMutation?: string,
  allowedMocks?: string,
): VerificationEntry {
  const entry: VerificationEntry = {
    testName,
    description,
    status,
  };
  if (file !== undefined) {
    entry.file = file;
  }
  if (vacuityGuard !== undefined) {
    entry.vacuityGuard = vacuityGuard;
  }
  if (negativeControl !== undefined) {
    entry.negativeControl = negativeControl;
  }
  if (falsifyingMutation !== undefined) {
    entry.falsifyingMutation = falsifyingMutation;
  }
  if (allowedMocks !== undefined) {
    entry.allowedMocks = allowedMocks;
  }
  return entry;
}

/**
 * Parses verification entries from a Verification subsection.
 * The format is YAML-like with key: value pairs in list items.
 */
function parseVerification(section: OrgaSection): VerificationEntry[] {
  const entries: VerificationEntry[] = [];
  const lists = findLists(section);

  for (const list of lists) {
    for (const child of list.children ?? []) {
      if (isListItem(child)) {
        const text = getListItemText(child);
        const entry = parseVerificationEntry(text);
        if (entry) {
          entries.push(entry);
        }
      }
    }
  }

  return entries;
}

/**
 * Parses a single verification entry from YAML-like text.
 */
function parseVerificationEntry(text: string): VerificationEntry | null {
  const lines = text.split('\n');

  let testName: string | undefined;
  let description: string | undefined;
  let status: VerificationStatus | undefined;
  let file: string | undefined;
  let vacuityGuard: string | undefined;
  let negativeControl: string | undefined;
  let falsifyingMutation: string | undefined;
  let allowedMocks: string | undefined;

  for (const line of lines) {
    const trimmed = line.trim();

    // Skip comments
    if (trimmed.startsWith(';;')) continue;

    // Parse YAML-like key: value
    const kvMatch = trimmed.match(/^-?\s*(\w+):\s*(.*)$/);
    if (kvMatch) {
      const [, key, value] = kvMatch;
      const lowerKey = key?.toLowerCase() ?? '';

      switch (lowerKey) {
        case 'test_name':
          testName = value?.trim();
          break;
        case 'description':
          description = value?.trim();
          break;
        case 'status':
          status = value?.trim() as VerificationStatus;
          break;
        case 'file':
          file = value?.trim();
          break;
        case 'vacuity_guard':
        case 'anti_vacuity':
          vacuityGuard = value?.trim();
          break;
        case 'negative_control':
        case 'control_arm':
          negativeControl = value?.trim();
          break;
        case 'falsifying_mutation':
        case 'mutation':
        case 'falsifier':
          falsifyingMutation = value?.trim();
          break;
        case 'allowed_mocks':
          allowedMocks = value?.trim();
          break;
      }
    }
  }

  if (!testName) return null;

  return createVerificationEntry(
    testName,
    description ?? '',
    status ?? 'pending',
    file,
    vacuityGuard,
    negativeControl,
    falsifyingMutation,
    allowedMocks,
  );
}

/**
 * Parses key source files from a Key Source Files subsection.
 * Format: - path/to/file - Description
 */
function parseSourceFiles(section: OrgaSection): SourceFileEntry[] {
  const files: SourceFileEntry[] = [];
  const lists = findLists(section);

  for (const list of lists) {
    for (const child of list.children ?? []) {
      if (isListItem(child)) {
        const text = getListItemText(child);
        // Parse: path/to/file - Description
        const fileMatch = text.match(/^([^\s-]+)\s+-\s+(.+)$/);
        if (fileMatch) {
          const [, path, description] = fileMatch;
          files.push({
            path: path?.trim() ?? '',
            description: description?.trim() ?? '',
          });
        }
      }
    }
  }

  return files;
}

/**
 * Parses outstanding tasks from an Outstanding Tasks subsection.
 * Only unchecked checkbox items are included.
 */
function parseOutstandingTasks(section: OrgaSection): string[] {
  const tasks: string[] = [];
  const lists = findLists(section);

  for (const list of lists) {
    for (const child of list.children ?? []) {
      if (isListItem(child)) {
        const checked = getCheckboxState(child);
        // Only include unchecked items
        if (checked === false) {
          const description = getListItemText(child);
          tasks.push(description);
        }
      }
    }
  }

  return tasks;
}

/**
 * Parses the References section.
 */
function parseReferencesSection(section: OrgaSection): string[] {
  const refs: string[] = [];
  const lists = findLists(section);

  for (const list of lists) {
    for (const child of list.children ?? []) {
      if (isListItem(child)) {
        // Extract link paths from the list item
        const paths = extractLinkPaths(child);
        refs.push(...paths);
      }
    }
  }

  return refs;
}

/**
 * Parses a milestone file or split milestone directory from a path.
 *
 * @param filePath - Path to the milestone file or split milestone directory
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
    return parseSplitMilestoneDirectory(filePath);
  }

  const content = await fs.readFile(filePath, 'utf-8');
  const parsed = parseDocument(content);
  const statusFile = statusFileFromDocument(content, parsed, options);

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
          const indexEntries = parseMilestoneIndexEntries(milestoneIndexSection, content, rootPath);
          return indexEntries.length > 0
            ? indexEntries
            : parseMilestoneGroupEntries(milestoneGroupsSection, content, rootPath);
        })();

  if (wikiEntries.length === 0) {
    return statusFile;
  }

  const milestones: Milestone[] = [];
  for (const entry of wikiEntries) {
    const milestone = await parseMilestoneDetailPage(entry);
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

async function parseSplitMilestoneDirectory(dirPath: string): Promise<StatusFile> {
  const rootPath = path.resolve(dirPath);
  const pagePaths = await collectMilestonePagePaths(rootPath);
  const entries: MilestoneWikiEntry[] = [];

  for (const pagePath of pagePaths) {
    const entry = await parseSplitMilestoneDirectoryEntry(rootPath, pagePath);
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
    milestones.push(await parseMilestoneDetailPage(entry));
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
): Promise<MilestoneWikiEntry | undefined> {
  const content = await fs.readFile(pagePath, 'utf-8');
  const { topLevelSections } = parseDocument(content);
  const metadataSection =
    findSectionByHeadline(topLevelSections, 'Split Milestone Page') ??
    findSectionByHeadline(topLevelSections, 'Milestone Page') ??
    findSectionByHeadline(topLevelSections, 'Document');

  if (!metadataSection) return undefined;
  const props = metadataSection.properties ?? {};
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

async function parseMilestoneDetailPage(entry: MilestoneWikiEntry): Promise<Milestone> {
  const content = await fs.readFile(entry.pagePath, 'utf-8');
  const { topLevelSections } = parseDocument(content);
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
