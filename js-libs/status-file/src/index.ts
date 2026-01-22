/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * @agent-harbor/status-file - Org-mode status file parser and writer.
 *
 * This package provides tools for reading and writing .status.org files,
 * which are used to track progress on multi-milestone projects in Agent Harbor.
 *
 * @example
 * ```typescript
 * import {
 *   parseStatusFile,
 *   writeStatusFile,
 *   getCurrentMilestone,
 *   advanceToNextMilestone,
 * } from '@agent-harbor/status-file';
 *
 * // Parse a status file
 * const content = await fs.readFile('project.status.org', 'utf-8');
 * const statusFile = parseStatusFile(content);
 *
 * // Get current milestone
 * const current = getCurrentMilestone(statusFile);
 * console.log('Working on:', current?.name);
 *
 * // Update and write back
 * const updated = advanceToNextMilestone(statusFile);
 * if (updated) {
 *   const output = writeStatusFile(updated);
 *   await fs.writeFile('project.status.org', output);
 * }
 * ```
 *
 * @packageDocumentation
 */

// Re-export types
export type {
  StatusFile,
  Milestone,
  MilestoneStatus,
  Deliverable,
  VerificationEntry,
  VerificationStatus,
  SourceFileEntry,
} from './types.js';

// Re-export error types
export { StatusFileParseError } from './types.js';

// Re-export parser functions
export {
  parseStatusFile,
  parseStatusFileFromPath,
  getCurrentMilestone,
  getNextMilestone,
  areAllDeliverablesCompleted,
  areAllTestsPassing,
  isMilestoneReady,
} from './parser.js';

// Re-export writer functions
export {
  writeStatusFile,
  writeStatusFileToPath,
  updateDocumentProperties,
  updateLastUpdated,
  updateMilestone,
  markDeliverableCompleted,
  updateVerificationStatus,
  advanceToNextMilestone,
  addOutstandingTask,
  removeOutstandingTask,
  addKeySourceFile,
  updateImplementationDetails,
  appendImplementationDetails,
  addDeliverable,
  addVerificationEntry,
} from './writer.js';
