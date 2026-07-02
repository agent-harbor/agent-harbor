/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Parser for org-mode milestone files.
 *
 * Parses .milestones.org files into structured data following the specification
 * in specs/Public/Milestones-Files.md.
 *
 * This parser uses the `orga` package to parse org-mode content into an AST,
 * then walks the AST to extract our milestone file structure.
 *
 * @see specs/Public/Milestones-Files.md
 * @see https://github.com/orgapp/orgajs - orga parser documentation
 */
import type { Milestone, StatusFile } from './types.js';
/**
 * Parses milestone Org content into structured data.
 *
 * @param content - Raw content of the milestone file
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
export declare function parseStatusFile(content: string): StatusFile;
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
export declare function parseStatusFileFromPath(filePath: string): Promise<StatusFile>;
/**
 * Gets the current milestone from a status file.
 *
 * @param statusFile - Parsed status file
 * @returns Current milestone or undefined if not found
 */
export declare function getCurrentMilestone(statusFile: StatusFile): Milestone | undefined;
/**
 * Returns true when a milestone still has outstanding work (i.e. its status is
 * not `completed` / not one of the terminal states).
 */
export declare function isMilestoneIncomplete(milestone: Milestone): boolean;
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
export declare function findFirstIncompleteMilestone(statusFile: StatusFile): Milestone | undefined;
/**
 * Gets the next milestone after the current one.
 *
 * @param statusFile - Parsed status file
 * @returns Next milestone or undefined if at the end
 */
export declare function getNextMilestone(statusFile: StatusFile): Milestone | undefined;
/**
 * Checks if all deliverables in a milestone are completed.
 *
 * @param milestone - Milestone to check
 * @returns true if all deliverables are completed
 */
export declare function areAllDeliverablesCompleted(milestone: Milestone): boolean;
/**
 * Checks if all verification tests are passing.
 *
 * @param milestone - Milestone to check
 * @returns true if all tests are passing
 */
export declare function areAllTestsPassing(milestone: Milestone): boolean;
/**
 * Determines if a milestone is ready for completion.
 *
 * A milestone is ready for completion when all deliverables are checked
 * and all verification tests are passing.
 *
 * @param milestone - Milestone to check
 * @returns true if the milestone can be marked as completed
 */
export declare function isMilestoneReady(milestone: Milestone): boolean;
//# sourceMappingURL=parser.d.ts.map