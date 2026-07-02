/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Writer for org-mode milestone files.
 *
 * Converts structured data back to .milestones.org format following the
 * specification in specs/Public/Milestones-Files.md.
 *
 * @see specs/Public/Milestones-Files.md
 */
import type { Milestone, SourceFileEntry, StatusFile, VerificationEntry } from './types.js';
/**
 * Converts a structured StatusFile to org-mode format.
 *
 * @param statusFile - Structured status file data
 * @returns Org-mode formatted string
 *
 * @example
 * ```typescript
 * const content = writeStatusFile(statusFile);
 * await fs.writeFile('project.milestones.org', content);
 * ```
 */
export declare function writeStatusFile(statusFile: StatusFile): string;
/**
 * Writes a milestone file to disk.
 *
 * @param filePath - Path to write the file
 * @param statusFile - Structured status file data
 *
 * @example
 * ```typescript
 * await writeStatusFileToPath('./project.milestones.org', statusFile);
 * ```
 */
export declare function writeStatusFileToPath(filePath: string, statusFile: StatusFile): Promise<void>;
/**
 * Surgically set the Document section's `:current_milestone:` pointer in a raw
 * single-file `.milestones.org`, preserving all other content exactly.
 */
export declare function setCurrentMilestoneInText(content: string, milestoneId: string): string;
/**
 * Surgically set a milestone heading's `:status:` in a raw single-file
 * `.milestones.org`, preserving all other content exactly.
 */
export declare function setMilestoneStatusInText(content: string, milestoneId: string, status: string): string;
/**
 * Read a single-file `.milestones.org`, surgically set `:current_milestone:` to
 * `milestoneId`, and write it back — without a lossy full re-serialization.
 */
export declare function setCurrentMilestoneInFile(filePath: string, milestoneId: string): Promise<void>;
/**
 * Read a single-file `.milestones.org`, surgically set the given milestone's
 * `:status:` (and, when `advanceCurrentTo` is provided, the
 * `:current_milestone:` pointer) in one read-modify-write, preserving all other
 * content exactly.
 */
export declare function setMilestoneStatusInFile(filePath: string, milestoneId: string, status: string, advanceCurrentTo?: string): Promise<void>;
/**
 * Updates the document section properties.
 *
 * @param statusFile - Status file to update
 * @param updates - Properties to update
 * @returns Updated status file (new instance)
 */
export declare function updateDocumentProperties(statusFile: StatusFile, updates: Partial<StatusFile['document']>): StatusFile;
/**
 * Updates the last_updated property to today's date.
 *
 * @param statusFile - Status file to update
 * @returns Updated status file (new instance)
 */
export declare function updateLastUpdated(statusFile: StatusFile): StatusFile;
/**
 * Updates a specific milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone to update
 * @param updates - Milestone properties to update
 * @returns Updated status file (new instance)
 */
export declare function updateMilestone(statusFile: StatusFile, milestoneId: string, updates: Partial<Milestone>): StatusFile;
/**
 * Marks a deliverable as completed.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone containing the deliverable
 * @param deliverableIndex - Index of the deliverable (0-based)
 * @returns Updated status file (new instance)
 */
export declare function markDeliverableCompleted(statusFile: StatusFile, milestoneId: string, deliverableIndex: number): StatusFile;
/**
 * Updates a verification entry status.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone containing the entry
 * @param testName - Name of the test to update
 * @param status - New status
 * @returns Updated status file (new instance)
 */
export declare function updateVerificationStatus(statusFile: StatusFile, milestoneId: string, testName: string, status: VerificationEntry['status']): StatusFile;
/**
 * Advances to the next milestone.
 *
 * Marks the current milestone as completed and updates current_milestone
 * to the next milestone.
 *
 * @param statusFile - Status file to update
 * @returns Updated status file (new instance), or null if already at last milestone
 */
export declare function advanceToNextMilestone(statusFile: StatusFile): StatusFile | null;
/**
 * Adds an outstanding task to a milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone to add task to
 * @param task - Task description
 * @returns Updated status file (new instance)
 */
export declare function addOutstandingTask(statusFile: StatusFile, milestoneId: string, task: string): StatusFile;
/**
 * Removes a completed outstanding task.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param taskIndex - Index of task to remove (0-based)
 * @returns Updated status file (new instance)
 */
export declare function removeOutstandingTask(statusFile: StatusFile, milestoneId: string, taskIndex: number): StatusFile;
/**
 * Adds a key source file to a milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param file - Source file entry
 * @returns Updated status file (new instance)
 */
export declare function addKeySourceFile(statusFile: StatusFile, milestoneId: string, file: SourceFileEntry): StatusFile;
/**
 * Updates implementation details for a milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param details - New implementation details
 * @returns Updated status file (new instance)
 */
export declare function updateImplementationDetails(statusFile: StatusFile, milestoneId: string, details: string): StatusFile;
/**
 * Appends to implementation details.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param additionalDetails - Details to append
 * @returns Updated status file (new instance)
 */
export declare function appendImplementationDetails(statusFile: StatusFile, milestoneId: string, additionalDetails: string): StatusFile;
/**
 * Adds a new deliverable to a milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param description - Deliverable description
 * @returns Updated status file (new instance)
 */
export declare function addDeliverable(statusFile: StatusFile, milestoneId: string, description: string): StatusFile;
/**
 * Adds a new verification entry to a milestone.
 *
 * @param statusFile - Status file to update
 * @param milestoneId - ID of milestone
 * @param entry - Verification entry (without file initially)
 * @returns Updated status file (new instance)
 */
export declare function addVerificationEntry(statusFile: StatusFile, milestoneId: string, entry: Omit<VerificationEntry, 'file'>): StatusFile;
//# sourceMappingURL=writer.d.ts.map