/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Parser for org-mode status files.
 *
 * Parses .status.org files into structured data following the specification
 * in specs/Public/Status-Files.md.
 *
 * @see specs/Public/Status-Files.md
 */

import * as fs from 'node:fs/promises';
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
// Types
// =============================================================================

/**
 * Raw parsed properties from a :PROPERTIES: drawer.
 */
interface PropertyDrawer {
  [key: string]: string;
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
  const lines = content.split('\n');
  let currentLine = 0;

  // Helper to get current line
  const getCurrentLine = (): string => lines[currentLine] ?? '';
  const hasMoreLines = (): boolean => currentLine < lines.length;
  const advanceLine = (): void => {
    currentLine++;
  };

  // Parse title
  const titleMatch = getCurrentLine().match(/^#\+TITLE:\s*(.+)$/i);
  if (!titleMatch) {
    throw new StatusFileParseError('Missing #+TITLE header', 1);
  }
  const title = titleMatch[1]?.trim() ?? '';
  advanceLine();

  // Skip empty lines
  while (hasMoreLines() && getCurrentLine().trim() === '') {
    advanceLine();
  }

  // Parse Document section
  if (!getCurrentLine().match(/^\*\s+Document\s*$/i)) {
    throw new StatusFileParseError('Missing * Document section', currentLine + 1);
  }
  advanceLine();

  const documentProps = parsePropertyDrawer(lines, currentLine);
  currentLine = documentProps.endLine;

  const document = {
    nextSteps: documentProps.props['next_steps'] ?? '',
    lastUpdated: documentProps.props['last_updated'] ?? '',
    currentMilestone: documentProps.props['current_milestone'] ?? '',
  };

  // Skip to Introduction section
  while (hasMoreLines() && !getCurrentLine().match(/^\*\s+Introduction\s*$/i)) {
    advanceLine();
  }

  if (!hasMoreLines()) {
    throw new StatusFileParseError('Missing * Introduction section');
  }
  advanceLine();

  const introProps = parsePropertyDrawer(lines, currentLine);
  currentLine = introProps.endLine;

  // Parse introduction content until next section
  const introContent: string[] = [];
  while (hasMoreLines() && !getCurrentLine().match(/^\*\s+/)) {
    introContent.push(getCurrentLine());
    advanceLine();
  }

  const introduction = {
    initiativeGoals: introProps.props['initiative_goals'] ?? '',
    relatedSpecs: parseOrgLinks(introProps.props['related_specs'] ?? ''),
    content: introContent.join('\n').trim(),
  };

  // Skip to Milestones section
  while (hasMoreLines() && !getCurrentLine().match(/^\*\s+Milestones\s*$/i)) {
    advanceLine();
  }

  if (!hasMoreLines()) {
    throw new StatusFileParseError('Missing * Milestones section');
  }
  advanceLine();

  // Parse milestones
  const milestones: Milestone[] = [];
  while (hasMoreLines()) {
    // Check for milestone header (** M0: Name, ** M1: Name, etc.)
    const milestoneMatch = getCurrentLine().match(/^\*\*\s+(M\d+):\s*(.+)$/);

    if (milestoneMatch) {
      const [, id, name] = milestoneMatch;
      advanceLine();

      // Parse milestone properties
      const milestoneProps = parsePropertyDrawer(lines, currentLine);
      currentLine = milestoneProps.endLine;

      const status = milestoneProps.props['status'] ?? 'planned';

      // Parse milestone subsections
      let deliverables: Deliverable[] = [];
      let verification: VerificationEntry[] = [];
      let implementationDetails = '';
      let keySourceFiles: SourceFileEntry[] = [];
      let outstandingTasks: string[] = [];

      while (
        hasMoreLines() &&
        !getCurrentLine().match(/^\*\*\s+M\d+:/) &&
        !getCurrentLine().match(/^\*\s+References/)
      ) {
        const subsectionMatch = getCurrentLine().match(/^\*\*\*\s+(.+)$/);

        if (subsectionMatch) {
          const subsectionName = subsectionMatch[1]?.trim() ?? '';
          advanceLine();

          if (subsectionName.toLowerCase() === 'deliverables') {
            deliverables = parseDeliverables(lines, currentLine);
            currentLine = skipUntilNextSection(lines, currentLine);
          } else if (subsectionName.toLowerCase() === 'verification') {
            verification = parseVerification(lines, currentLine);
            currentLine = skipUntilNextSection(lines, currentLine);
          } else if (subsectionName.toLowerCase() === 'implementation details') {
            const { content: detailContent, endLine } = parseMultilineContent(lines, currentLine);
            implementationDetails = detailContent;
            currentLine = endLine;
          } else if (subsectionName.toLowerCase() === 'key source files') {
            keySourceFiles = parseSourceFiles(lines, currentLine);
            currentLine = skipUntilNextSection(lines, currentLine);
          } else if (subsectionName.toLowerCase() === 'outstanding tasks') {
            outstandingTasks = parseCheckboxList(lines, currentLine);
            currentLine = skipUntilNextSection(lines, currentLine);
          } else {
            // Skip unknown subsections
            currentLine = skipUntilNextSection(lines, currentLine);
          }
        } else {
          advanceLine();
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
    } else if (getCurrentLine().match(/^\*\s+References/)) {
      // Stop at References section
      break;
    } else {
      advanceLine();
    }
  }

  // Parse optional References section
  let references: string[] | undefined;
  if (hasMoreLines() && getCurrentLine().match(/^\*\s+References/i)) {
    advanceLine();
    references = parseReferences(lines, currentLine);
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
// Helper Functions
// =============================================================================

/**
 * Parses a :PROPERTIES: drawer block.
 */
function parsePropertyDrawer(
  lines: string[],
  startLine: number,
): { props: PropertyDrawer; endLine: number } {
  let currentLine = startLine;
  const props: PropertyDrawer = {};

  // Skip empty lines
  while (currentLine < lines.length && lines[currentLine]?.trim() === '') {
    currentLine++;
  }

  // Check for :PROPERTIES: start
  if (!lines[currentLine]?.trim().match(/^:PROPERTIES:\s*$/i)) {
    return { props, endLine: currentLine };
  }
  currentLine++;

  // Parse properties until :END:
  while (currentLine < lines.length) {
    const line = lines[currentLine]?.trim() ?? '';

    if (line.match(/^:END:\s*$/i)) {
      currentLine++;
      break;
    }

    // Parse property line :name: value
    const propMatch = line.match(/^:([^:]+):\s*(.*)$/);
    if (propMatch) {
      const [, name, value] = propMatch;
      if (name) {
        props[name.toLowerCase()] = value?.trim() ?? '';
      }
    }

    currentLine++;
  }

  return { props, endLine: currentLine };
}

/**
 * Parses org-mode links like [[file:path][name]] into an array of paths.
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
 * Parses a deliverables list (checkbox items).
 */
function parseDeliverables(lines: string[], startLine: number): Deliverable[] {
  const deliverables: Deliverable[] = [];
  let currentLine = startLine;

  while (currentLine < lines.length) {
    const line = lines[currentLine]?.trim() ?? '';

    // Stop at next section
    if (line.match(/^\*+\s+/)) {
      break;
    }

    // Parse checkbox item: - [ ] or - [x] or - [X]
    const checkboxMatch = line.match(/^-\s+\[([ xX])\]\s*(.+)$/);
    if (checkboxMatch) {
      const [, checked, description] = checkboxMatch;
      deliverables.push({
        description: description?.trim() ?? '',
        completed: checked?.toLowerCase() === 'x',
      });
    }

    currentLine++;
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
 * Parses a verification section with YAML-like entries.
 */
function parseVerification(lines: string[], startLine: number): VerificationEntry[] {
  const entries: VerificationEntry[] = [];
  let currentLine = startLine;

  // Track current entry being built
  let testName: string | undefined;
  let description: string | undefined;
  let status: VerificationStatus | undefined;
  let file: string | undefined;

  const saveEntry = () => {
    if (testName) {
      entries.push(createVerificationEntry(testName, description ?? '', status ?? 'pending', file));
    }
  };

  while (currentLine < lines.length) {
    const line = lines[currentLine]?.trim() ?? '';

    // Stop at next section
    if (line.match(/^\*+\s+/)) {
      break;
    }

    // Skip comments (lines starting with ;;)
    if (line.startsWith(';;')) {
      currentLine++;
      continue;
    }

    // Parse YAML-like key: value
    const kvMatch = line.match(/^-?\s*(\w+):\s*(.*)$/);
    if (kvMatch) {
      const [, key, value] = kvMatch;
      const lowerKey = key?.toLowerCase() ?? '';

      // Start of new entry
      if (lowerKey === 'test_name') {
        // Save previous entry if exists
        saveEntry();
        // Reset for new entry
        testName = value?.trim();
        description = undefined;
        status = undefined;
        file = undefined;
      } else if (lowerKey === 'description') {
        description = value?.trim();
      } else if (lowerKey === 'status') {
        status = value?.trim() as VerificationStatus;
      } else if (lowerKey === 'file') {
        file = value?.trim();
      }
    }

    currentLine++;
  }

  // Save last entry
  saveEntry();

  return entries;
}

/**
 * Parses key source files section.
 */
function parseSourceFiles(lines: string[], startLine: number): SourceFileEntry[] {
  const files: SourceFileEntry[] = [];
  let currentLine = startLine;

  while (currentLine < lines.length) {
    const line = lines[currentLine]?.trim() ?? '';

    // Stop at next section
    if (line.match(/^\*+\s+/)) {
      break;
    }

    // Parse: - path/to/file - Description
    const fileMatch = line.match(/^-\s+([^\s-]+)\s+-\s+(.+)$/);
    if (fileMatch) {
      const [, path, description] = fileMatch;
      files.push({
        path: path?.trim() ?? '',
        description: description?.trim() ?? '',
      });
    }

    currentLine++;
  }

  return files;
}

/**
 * Parses a simple checkbox list for outstanding tasks.
 */
function parseCheckboxList(lines: string[], startLine: number): string[] {
  const items: string[] = [];
  let currentLine = startLine;

  while (currentLine < lines.length) {
    const line = lines[currentLine]?.trim() ?? '';

    // Stop at next section
    if (line.match(/^\*+\s+/)) {
      break;
    }

    // Parse checkbox item (unchecked only for outstanding)
    const checkboxMatch = line.match(/^-\s+\[\s*\]\s*(.+)$/);
    if (checkboxMatch) {
      items.push(checkboxMatch[1]?.trim() ?? '');
    }

    currentLine++;
  }

  return items;
}

/**
 * Parses multiline content until next section.
 */
function parseMultilineContent(
  lines: string[],
  startLine: number,
): { content: string; endLine: number } {
  const contentLines: string[] = [];
  let currentLine = startLine;

  while (currentLine < lines.length) {
    const line = lines[currentLine] ?? '';

    // Stop at next section
    if (line.trim().match(/^\*+\s+/)) {
      break;
    }

    contentLines.push(line);
    currentLine++;
  }

  return {
    content: contentLines.join('\n').trim(),
    endLine: currentLine,
  };
}

/**
 * Parses references section (list of links).
 */
function parseReferences(lines: string[], startLine: number): string[] {
  const refs: string[] = [];
  let currentLine = startLine;

  while (currentLine < lines.length) {
    const line = lines[currentLine]?.trim() ?? '';

    // Stop at next top-level section
    if (line.match(/^\*\s+/)) {
      break;
    }

    // Parse org links
    const links = parseOrgLinks(line);
    refs.push(...links);

    currentLine++;
  }

  return refs;
}

/**
 * Skips lines until the next section header.
 */
function skipUntilNextSection(lines: string[], startLine: number): number {
  let currentLine = startLine;

  while (currentLine < lines.length) {
    const line = lines[currentLine]?.trim() ?? '';
    if (line.match(/^\*+\s+/)) {
      break;
    }
    currentLine++;
  }

  return currentLine;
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
