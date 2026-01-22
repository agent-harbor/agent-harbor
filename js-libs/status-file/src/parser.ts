/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Parser for org-mode status files.
 *
 * Parses .status.org files into structured data following the specification
 * in specs/Public/Status-Files.md.
 *
 * This parser uses the `orga` package to parse org-mode content into an AST,
 * then walks the AST to extract our status file structure.
 *
 * @see specs/Public/Status-Files.md
 * @see https://github.com/orgapp/orgajs - orga parser documentation
 */

import * as fs from 'node:fs/promises';
import { parse } from 'orga';
import type {
  Deliverable,
  Milestone,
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

function _isLinkPath(node: OrgaNode): node is OrgaLinkPath {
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
 * Parses a status.org file content into structured data.
 *
 * @param content - Raw content of the status file
 * @returns Parsed status file structure
 * @throws StatusFileParseError if parsing fails
 *
 * @example
 * ```typescript
 * const content = await fs.readFile('project.status.org', 'utf-8');
 * const statusFile = parseStatusFile(content);
 * console.log(statusFile.milestones);
 * ```
 */
export function parseStatusFile(content: string): StatusFile {
  // Parse org-mode content into AST using orga
  const ast = parse(content) as OrgaDocument;

  // Extract title from document properties (orga extracts #+TITLE automatically)
  const title = ast.properties?.['title'] ?? '';
  if (!title) {
    throw new StatusFileParseError('Missing #+TITLE header', 1);
  }

  // Get all top-level sections
  const topLevelSections = getSectionChildren(ast);

  // Find and parse Document section
  const documentSection = findSectionByHeadline(topLevelSections, 'Document');
  if (!documentSection) {
    throw new StatusFileParseError('Missing * Document section');
  }
  const document = parseDocumentSection(documentSection);

  // Find and parse Introduction section
  const introductionSection = findSectionByHeadline(topLevelSections, 'Introduction');
  if (!introductionSection) {
    throw new StatusFileParseError('Missing * Introduction section');
  }
  const introduction = parseIntroductionSection(introductionSection);

  // Find and parse Milestones section
  const milestonesSection = findSectionByHeadline(topLevelSections, 'Milestones');
  if (!milestonesSection) {
    throw new StatusFileParseError('Missing * Milestones section');
  }
  const milestones = parseMilestonesSection(milestonesSection);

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

    // Parse milestone header (M0: Name, M1: Name, etc.)
    const milestoneMatch = headlineText.match(/^(M\d+):\s*(.+)$/);
    if (!milestoneMatch) continue;

    const [, id, name] = milestoneMatch;
    const props = milestoneSection.properties ?? {};
    const status = props['status'] ?? 'planned';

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

    milestones.push({
      id: id ?? '',
      name: name?.trim() ?? '',
      status: status as Milestone['status'],
      deliverables,
      verification,
      implementationDetails,
      keySourceFiles,
      outstandingTasks,
    });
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
): VerificationEntry {
  const entry: VerificationEntry = {
    testName,
    description,
    status,
  };
  if (file !== undefined) {
    entry.file = file;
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
      }
    }
  }

  if (!testName) return null;

  return createVerificationEntry(testName, description ?? '', status ?? 'pending', file);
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
 * Parses a status file from a file path.
 *
 * @param filePath - Path to the status.org file
 * @returns Parsed status file structure
 *
 * @example
 * ```typescript
 * const statusFile = await parseStatusFileFromPath('./project.status.org');
 * ```
 */
export async function parseStatusFileFromPath(filePath: string): Promise<StatusFile> {
  const content = await fs.readFile(filePath, 'utf-8');
  return parseStatusFile(content);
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
