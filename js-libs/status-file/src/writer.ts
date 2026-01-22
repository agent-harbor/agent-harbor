/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Writer for org-mode status files.
 *
 * Converts structured data back to .status.org format following the specification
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
} from './types.js';

// =============================================================================
// Writer Implementation
// =============================================================================

/**
 * Converts a structured StatusFile to org-mode format.
 *
 * @param statusFile - Structured status file data
 * @returns Org-mode formatted string
 *
 * @example
 * ```typescript
 * const content = writeStatusFile(statusFile);
 * await fs.writeFile('project.status.org', content);
 * ```
 */
export function writeStatusFile(statusFile: StatusFile): string {
  const lines: string[] = [];

  // Title
  lines.push(`#+TITLE: ${statusFile.title}`);
  lines.push('');

  // Document section
  lines.push('* Document');
  lines.push('  :PROPERTIES:');
  lines.push(`  :next_steps: ${statusFile.document.nextSteps}`);
  lines.push(`  :last_updated: ${statusFile.document.lastUpdated}`);
  lines.push(`  :current_milestone: ${statusFile.document.currentMilestone}`);
  lines.push('  :END:');
  lines.push('');

  // Introduction section
  lines.push('* Introduction');
  lines.push('  :PROPERTIES:');
  lines.push(`  :initiative_goals: ${statusFile.introduction.initiativeGoals}`);
  lines.push(`  :related_specs: ${formatOrgLinks(statusFile.introduction.relatedSpecs)}`);
  lines.push('  :END:');
  lines.push('');
  if (statusFile.introduction.content) {
    // Indent content with 2 spaces
    const indentedContent = statusFile.introduction.content
      .split('\n')
      .map(line => (line ? `  ${line}` : ''))
      .join('\n');
    lines.push(indentedContent);
    lines.push('');
  }

  // Milestones section
  lines.push('* Milestones');
  lines.push('');

  for (const milestone of statusFile.milestones) {
    lines.push(...formatMilestone(milestone));
    lines.push('');
  }

  // References section (if present)
  if (statusFile.references && statusFile.references.length > 0) {
    lines.push('* References');
    for (const ref of statusFile.references) {
      lines.push(`  - [[file:${ref}][${getRefName(ref)}]]`);
    }
    lines.push('');
  }

  return lines.join('\n');
}

/**
 * Writes a status file to disk.
 *
 * @param filePath - Path to write the file
 * @param statusFile - Structured status file data
 *
 * @example
 * ```typescript
 * await writeStatusFileToPath('./project.status.org', statusFile);
 * ```
 */
export async function writeStatusFileToPath(
  filePath: string,
  statusFile: StatusFile,
): Promise<void> {
  const content = writeStatusFile(statusFile);
  await fs.writeFile(filePath, content, 'utf-8');
}

// =============================================================================
// Formatting Helpers
// =============================================================================

/**
 * Formats a milestone to org-mode lines.
 */
function formatMilestone(milestone: Milestone): string[] {
  const lines: string[] = [];

  // Milestone header
  lines.push(`** ${milestone.id}: ${milestone.name}`);
  lines.push('   :PROPERTIES:');
  lines.push(`   :status: ${milestone.status}`);
  lines.push('   :END:');
  lines.push('');

  // Deliverables
  lines.push('*** Deliverables');
  for (const deliverable of milestone.deliverables) {
    lines.push(formatDeliverable(deliverable));
  }
  if (milestone.deliverables.length === 0) {
    lines.push('    (No deliverables defined)');
  }
  lines.push('');

  // Verification
  lines.push('*** Verification');
  for (const entry of milestone.verification) {
    lines.push(...formatVerificationEntry(entry));
  }
  if (milestone.verification.length === 0) {
    lines.push('    (No verification entries defined)');
  }
  lines.push('');

  // Implementation Details (only if not empty)
  if (milestone.implementationDetails) {
    lines.push('*** Implementation Details');
    const indentedDetails = milestone.implementationDetails
      .split('\n')
      .map(line => (line ? `    ${line}` : ''))
      .join('\n');
    lines.push(indentedDetails);
    lines.push('');
  }

  // Key Source Files (only if not empty)
  if (milestone.keySourceFiles.length > 0) {
    lines.push('*** Key Source Files');
    for (const file of milestone.keySourceFiles) {
      lines.push(formatSourceFile(file));
    }
    lines.push('');
  }

  // Outstanding Tasks (only if not empty)
  if (milestone.outstandingTasks.length > 0) {
    lines.push('*** Outstanding Tasks');
    for (const task of milestone.outstandingTasks) {
      lines.push(`    - [ ] ${task}`);
    }
    lines.push('');
  }

  return lines;
}

/**
 * Formats a deliverable as a checkbox item.
 */
function formatDeliverable(deliverable: Deliverable): string {
  const checkbox = deliverable.completed ? '[x]' : '[ ]';
  return `    - ${checkbox} ${deliverable.description}`;
}

/**
 * Formats a verification entry as YAML-like lines.
 */
function formatVerificationEntry(entry: VerificationEntry): string[] {
  const lines: string[] = [];
  lines.push(`    - test_name: ${entry.testName}`);
  if (entry.file) {
    lines.push(`      file: ${entry.file}`);
  }
  lines.push(`      description: ${entry.description}`);
  lines.push(`      status: ${entry.status}`);
  lines.push('');
  return lines;
}

/**
 * Formats a source file entry.
 */
function formatSourceFile(file: SourceFileEntry): string {
  return `    - ${file.path} - ${file.description}`;
}

/**
 * Formats a list of paths as org-mode links.
 */
function formatOrgLinks(paths: string[]): string {
  return paths.map(path => `[[file:${path}][${getRefName(path)}]]`).join(', ');
}

/**
 * Extracts a display name from a file path.
 */
function getRefName(path: string): string {
  // Get filename without extension
  const parts = path.split('/');
  const filename = parts[parts.length - 1] ?? path;
  return filename.replace(/\.[^.]+$/, '');
}

// =============================================================================
// Update Helpers
// =============================================================================

/**
 * Updates the document section properties.
 *
 * @param statusFile - Status file to update
 * @param updates - Properties to update
 * @returns Updated status file (new instance)
 */
export function updateDocumentProperties(
  statusFile: StatusFile,
  updates: Partial<StatusFile['document']>,
): StatusFile {
  return {
    ...statusFile,
    document: {
      ...statusFile.document,
      ...updates,
    },
  };
}

/**
 * Updates the last_updated property to today's date.
 *
 * @param statusFile - Status file to update
 * @returns Updated status file (new instance)
 */
export function updateLastUpdated(statusFile: StatusFile): StatusFile {
  const today = new Date().toISOString().split('T')[0] ?? '';
  return updateDocumentProperties(statusFile, { lastUpdated: today });
}

/**
 * Updates a specific milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone to update
 * @param updates - Milestone properties to update
 * @returns Updated status file (new instance)
 */
export function updateMilestone(
  statusFile: StatusFile,
  milestoneId: string,
  updates: Partial<Milestone>,
): StatusFile {
  return {
    ...statusFile,
    milestones: statusFile.milestones.map(m => (m.id === milestoneId ? { ...m, ...updates } : m)),
  };
}

/**
 * Marks a deliverable as completed.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone containing the deliverable
 * @param deliverableIndex - Index of the deliverable (0-based)
 * @returns Updated status file (new instance)
 */
export function markDeliverableCompleted(
  statusFile: StatusFile,
  milestoneId: string,
  deliverableIndex: number,
): StatusFile {
  return {
    ...statusFile,
    milestones: statusFile.milestones.map(m => {
      if (m.id !== milestoneId) return m;
      return {
        ...m,
        deliverables: m.deliverables.map((d, i) =>
          i === deliverableIndex ? { ...d, completed: true } : d,
        ),
      };
    }),
  };
}

/**
 * Updates a verification entry status.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone containing the entry
 * @param testName - Name of the test to update
 * @param status - New status
 * @returns Updated status file (new instance)
 */
export function updateVerificationStatus(
  statusFile: StatusFile,
  milestoneId: string,
  testName: string,
  status: VerificationEntry['status'],
): StatusFile {
  return {
    ...statusFile,
    milestones: statusFile.milestones.map(m => {
      if (m.id !== milestoneId) return m;
      return {
        ...m,
        verification: m.verification.map(v => (v.testName === testName ? { ...v, status } : v)),
      };
    }),
  };
}

/**
 * Advances to the next milestone.
 *
 * Marks the current milestone as completed and updates current_milestone
 * to the next milestone.
 *
 * @param statusFile - Status file to update
 * @returns Updated status file (new instance), or null if already at last milestone
 */
export function advanceToNextMilestone(statusFile: StatusFile): StatusFile | null {
  const currentId = statusFile.document.currentMilestone;
  const currentIndex = statusFile.milestones.findIndex(m => m.id === currentId);

  if (currentIndex === -1 || currentIndex >= statusFile.milestones.length - 1) {
    return null;
  }

  const nextMilestone = statusFile.milestones[currentIndex + 1];
  if (!nextMilestone) {
    return null;
  }

  // Mark current as completed and update current_milestone
  let updated = updateMilestone(statusFile, currentId, { status: 'completed' });
  updated = updateDocumentProperties(updated, {
    currentMilestone: nextMilestone.id,
  });
  updated = updateLastUpdated(updated);

  return updated;
}

/**
 * Adds an outstanding task to a milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone to add task to
 * @param task - Task description
 * @returns Updated status file (new instance)
 */
export function addOutstandingTask(
  statusFile: StatusFile,
  milestoneId: string,
  task: string,
): StatusFile {
  return {
    ...statusFile,
    milestones: statusFile.milestones.map(m => {
      if (m.id !== milestoneId) return m;
      return {
        ...m,
        outstandingTasks: [...m.outstandingTasks, task],
      };
    }),
  };
}

/**
 * Removes a completed outstanding task.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param taskIndex - Index of task to remove (0-based)
 * @returns Updated status file (new instance)
 */
export function removeOutstandingTask(
  statusFile: StatusFile,
  milestoneId: string,
  taskIndex: number,
): StatusFile {
  return {
    ...statusFile,
    milestones: statusFile.milestones.map(m => {
      if (m.id !== milestoneId) return m;
      return {
        ...m,
        outstandingTasks: m.outstandingTasks.filter((_, i) => i !== taskIndex),
      };
    }),
  };
}

/**
 * Adds a key source file to a milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param file - Source file entry
 * @returns Updated status file (new instance)
 */
export function addKeySourceFile(
  statusFile: StatusFile,
  milestoneId: string,
  file: SourceFileEntry,
): StatusFile {
  return {
    ...statusFile,
    milestones: statusFile.milestones.map(m => {
      if (m.id !== milestoneId) return m;
      return {
        ...m,
        keySourceFiles: [...m.keySourceFiles, file],
      };
    }),
  };
}

/**
 * Updates implementation details for a milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param details - New implementation details
 * @returns Updated status file (new instance)
 */
export function updateImplementationDetails(
  statusFile: StatusFile,
  milestoneId: string,
  details: string,
): StatusFile {
  return updateMilestone(statusFile, milestoneId, {
    implementationDetails: details,
  });
}

/**
 * Appends to implementation details.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param additionalDetails - Details to append
 * @returns Updated status file (new instance)
 */
export function appendImplementationDetails(
  statusFile: StatusFile,
  milestoneId: string,
  additionalDetails: string,
): StatusFile {
  const milestone = statusFile.milestones.find(m => m.id === milestoneId);
  if (!milestone) return statusFile;

  const newDetails = milestone.implementationDetails
    ? `${milestone.implementationDetails}\n\n${additionalDetails}`
    : additionalDetails;

  return updateImplementationDetails(statusFile, milestoneId, newDetails);
}

/**
 * Adds a new deliverable to a milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param description - Deliverable description
 * @returns Updated status file (new instance)
 */
export function addDeliverable(
  statusFile: StatusFile,
  milestoneId: string,
  description: string,
): StatusFile {
  return {
    ...statusFile,
    milestones: statusFile.milestones.map(m => {
      if (m.id !== milestoneId) return m;
      return {
        ...m,
        deliverables: [...m.deliverables, { description, completed: false }],
      };
    }),
  };
}

/**
 * Adds a new verification entry to a milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param entry - Verification entry (without file initially)
 * @returns Updated status file (new instance)
 */
export function addVerificationEntry(
  statusFile: StatusFile,
  milestoneId: string,
  entry: Omit<VerificationEntry, 'file'>,
): StatusFile {
  return {
    ...statusFile,
    milestones: statusFile.milestones.map(m => {
      if (m.id !== milestoneId) return m;
      return {
        ...m,
        verification: [...m.verification, entry],
      };
    }),
  };
}
