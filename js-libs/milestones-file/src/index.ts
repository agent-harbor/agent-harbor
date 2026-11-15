/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * @agent-harbor/milestones-file - Org-mode milestone file parser and writer.
 *
 * This package provides tools for reading and writing .milestones.org files,
 * which are used to track progress on multi-milestone projects in Agent Harbor.
 * Reading runs the `oq` CLI (https://github.com/agent-harbor/oq), which must be
 * on `PATH` or named by `AH_OQ_BIN`; see `./oq.ts`.
 *
 * @example
 * ```typescript
 * import {
 *   parseStatusFile,
 *   writeStatusFile,
 *   getCurrentMilestone,
 *   advanceToNextMilestone,
 * } from '@agent-harbor/milestones-file';
 *
 * // Parse a milestone file
 * const content = await fs.readFile('project.milestones.org', 'utf-8');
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
 *   await fs.writeFile('project.milestones.org', output);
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
  MilestoneComplexity,
  Deliverable,
  VerificationEntry,
  VerificationStatus,
  SourceFileEntry,
  MilestoneWikiMetadata,
  MilestoneWikiEntry,
} from './types.js';

// Re-export error types
export { StatusFileParseError } from './types.js';

// Re-export parser functions
export type { ParseStatusFileOptions } from './parser.js';
export {
  MILESTONES_SCHEMA_ASSET,
  parseStatusFile,
  parseStatusFileFromPath,
  getCurrentMilestone,
  getNextMilestone,
  findFirstIncompleteMilestone,
  isMilestoneIncomplete,
  areAllDeliverablesCompleted,
  areAllTestsPassing,
  isMilestoneReady,
} from './parser.js';

// Re-export the oq CLI adapter (also used by @agent-harbor/workflow-sdk)
export type { OqOptions, OqDiagnostic, OqValidation, AhLibAssetOptions } from './oq.js';
export {
  OQ_BIN_ENV,
  OqError,
  OqNotFoundError,
  oqQuery,
  oqValidate,
  resolveAhLibAsset,
  resolveOqCommand,
  withTemporaryOrgFile,
} from './oq.js';

// Re-export writer functions
export {
  writeStatusFile,
  writeStatusFileToPath,
  setCurrentMilestoneInText,
  setMilestoneStatusInText,
  setCurrentMilestoneInFile,
  setMilestoneStatusInFile,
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
