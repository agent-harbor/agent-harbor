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
import * as fs from 'node:fs/promises';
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
 * await fs.writeFile('project.milestones.org', content);
 * ```
 */
export function writeStatusFile(statusFile) {
    const lines = [];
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
export async function writeStatusFileToPath(filePath, statusFile) {
    if (statusFile.wiki) {
        await writeMilestoneWikiStatusFile(filePath, statusFile);
        return;
    }
    const content = writeStatusFile(statusFile);
    await fs.writeFile(filePath, content, 'utf-8');
}
async function writeMilestoneWikiStatusFile(filePath, statusFile) {
    const wiki = statusFile.wiki;
    if (!wiki)
        return;
    const rootPath = wiki.rootPath || filePath;
    const milestoneById = new Map(statusFile.milestones.map(milestone => [milestone.id, milestone]));
    if (wiki.rootKind !== 'directory') {
        let rootContent = await fs.readFile(rootPath, 'utf-8');
        rootContent = updateTopLevelSectionProperty(rootContent, 'Document', 'last_updated', statusFile.document.lastUpdated);
        rootContent = updateTopLevelSectionProperty(rootContent, 'Document', 'current_milestone', statusFile.document.currentMilestone);
        rootContent = updateMilestoneTableStatuses(rootContent, 'Milestone Index', milestoneById);
        rootContent = updateMilestoneTableStatuses(rootContent, 'Milestone Groups', milestoneById);
        rootContent = updateMilestoneStubStatuses(rootContent, milestoneById);
        await fs.writeFile(rootPath, rootContent, 'utf-8');
    }
    for (const entry of wiki.entries) {
        const milestone = milestoneById.get(entry.id);
        if (!milestone)
            continue;
        let pageContent = await fs.readFile(entry.pagePath, 'utf-8');
        pageContent = updateMilestoneHeadingProperty(pageContent, entry.id, 'status', milestone.status);
        await fs.writeFile(entry.pagePath, pageContent, 'utf-8');
    }
}
// =============================================================================
// Surgical (non-destructive) single-file updates
// =============================================================================
//
// The full `writeStatusFile` re-serialization is LOSSY: the parsed model does
// not capture org emphasis markers (`=code=`), free-form prose paragraphs, or
// milestone properties beyond `status`/`depends_on` (e.g. `:phase:`), so a
// round-trip through it rewrites and drops human-authored content. Milestone
// files are simultaneously loop state AND human-authored documentation, so the
// orchestrator must update only the specific fields it owns — the
// `:current_milestone:` pointer and a milestone's `:status:` — while leaving the
// rest of the file byte-for-byte intact. These helpers do that by editing the
// raw file text with the same surgical primitives the wiki path already uses.
/**
 * Surgically set the Document section's `:current_milestone:` pointer in a raw
 * single-file `.milestones.org`, preserving all other content exactly.
 */
export function setCurrentMilestoneInText(content, milestoneId) {
    return updateTopLevelSectionProperty(content, 'Document', 'current_milestone', milestoneId);
}
/**
 * Surgically set a milestone heading's `:status:` in a raw single-file
 * `.milestones.org`, preserving all other content exactly.
 */
export function setMilestoneStatusInText(content, milestoneId, status) {
    return updateMilestoneHeadingProperty(content, milestoneId, 'status', status);
}
/**
 * Read a single-file `.milestones.org`, surgically set `:current_milestone:` to
 * `milestoneId`, and write it back — without a lossy full re-serialization.
 */
export async function setCurrentMilestoneInFile(filePath, milestoneId) {
    const content = await fs.readFile(filePath, 'utf-8');
    await fs.writeFile(filePath, setCurrentMilestoneInText(content, milestoneId), 'utf-8');
}
/**
 * Read a single-file `.milestones.org`, surgically set the given milestone's
 * `:status:` (and, when `advanceCurrentTo` is provided, the
 * `:current_milestone:` pointer) in one read-modify-write, preserving all other
 * content exactly.
 */
export async function setMilestoneStatusInFile(filePath, milestoneId, status, advanceCurrentTo) {
    let content = await fs.readFile(filePath, 'utf-8');
    content = setMilestoneStatusInText(content, milestoneId, status);
    if (advanceCurrentTo !== undefined) {
        content = setCurrentMilestoneInText(content, advanceCurrentTo);
    }
    await fs.writeFile(filePath, content, 'utf-8');
}
function updateTopLevelSectionProperty(content, sectionTitle, property, value) {
    const lines = content.split('\n');
    const range = findSectionLineRange(lines, 1, sectionTitle);
    if (!range)
        return content;
    updatePropertyWithinRange(lines, range.start + 1, range.end, property, value);
    return lines.join('\n');
}
function updateMilestoneTableStatuses(content, sectionTitle, milestoneById) {
    const lines = content.split('\n');
    const range = findSectionLineRange(lines, 1, sectionTitle);
    if (!range)
        return content;
    let milestoneColumn;
    let statusColumn;
    for (let index = range.start + 1; index < range.end; index += 1) {
        const line = lines[index] ?? '';
        if (!isOrgTableLine(line)) {
            milestoneColumn = undefined;
            statusColumn = undefined;
            continue;
        }
        if (isOrgTableSeparator(line))
            continue;
        const cells = parseOrgTableLine(line);
        if (!cells)
            continue;
        const headerMilestoneColumn = cells.values.findIndex(cell => normalizeTableHeader(cell) === 'milestone');
        const headerStatusColumn = cells.values.findIndex(cell => normalizeTableHeader(cell) === 'status');
        if (headerMilestoneColumn !== -1) {
            milestoneColumn = headerMilestoneColumn;
            statusColumn = headerStatusColumn === -1 ? undefined : headerStatusColumn;
            continue;
        }
        if (milestoneColumn === undefined || statusColumn === undefined)
            continue;
        const milestoneId = cells.values[milestoneColumn]?.trim() ?? '';
        const milestone = milestoneById.get(milestoneId);
        if (!milestone)
            continue;
        lines[index] = replaceOrgTableCell(line, cells, statusColumn, milestone.status);
    }
    return lines.join('\n');
}
function updateMilestoneStubStatuses(content, milestoneById) {
    const lines = content.split('\n');
    const range = findSectionLineRange(lines, 1, 'Milestones');
    if (!range)
        return content;
    for (const milestone of milestoneById.values()) {
        updateMilestoneHeadingPropertyInLines(lines, range.start + 1, range.end, milestone.id, 'status', milestone.status);
    }
    return lines.join('\n');
}
function updateMilestoneHeadingProperty(content, milestoneId, property, value) {
    const lines = content.split('\n');
    updateMilestoneHeadingPropertyInLines(lines, 0, lines.length, milestoneId, property, value);
    return lines.join('\n');
}
function updateMilestoneHeadingPropertyInLines(lines, start, end, milestoneId, property, value) {
    const escapedId = escapeRegExp(milestoneId);
    for (let index = start; index < end; index += 1) {
        const line = lines[index] ?? '';
        const match = line.match(/^(\s*)(\*+)\s+(.+)$/);
        if (!match)
            continue;
        const headingText = match[3] ?? '';
        if (!new RegExp(`^${escapedId}:\\s+`).test(headingText))
            continue;
        const level = match[2]?.length ?? 1;
        const sectionEnd = findSectionEnd(lines, index + 1, end, level);
        updatePropertyWithinRange(lines, index + 1, sectionEnd, property, value);
        return;
    }
}
function updatePropertyWithinRange(lines, start, end, property, value) {
    const propertyPattern = new RegExp(`^(\\s*:${escapeRegExp(property)}:\\s*).*$`, 'i');
    for (let index = start; index < end; index += 1) {
        const match = lines[index]?.match(propertyPattern);
        if (match) {
            lines[index] = `${match[1]}${value}`;
            return;
        }
    }
    const endDrawerIndex = lines.findIndex((line, index) => index >= start && index < end && /^\s*:END:\s*$/i.test(line));
    if (endDrawerIndex !== -1) {
        const indent = lines[endDrawerIndex]?.match(/^(\s*)/)?.[1] ?? '';
        lines.splice(endDrawerIndex, 0, `${indent}:${property}: ${value}`);
    }
}
function findSectionLineRange(lines, level, sectionTitle) {
    for (let index = 0; index < lines.length; index += 1) {
        const match = lines[index]?.match(/^(\s*)(\*+)\s+(.+?)\s*$/);
        if (!match)
            continue;
        const headingLevel = match[2]?.length ?? 0;
        const headingTitle = match[3]?.trim() ?? '';
        if (headingLevel !== level || headingTitle.toLowerCase() !== sectionTitle.toLowerCase()) {
            continue;
        }
        return {
            start: index,
            end: findSectionEnd(lines, index + 1, lines.length, level),
        };
    }
    return undefined;
}
function findSectionEnd(lines, start, limit, level) {
    for (let index = start; index < limit; index += 1) {
        const match = lines[index]?.match(/^\s*(\*+)\s+/);
        if (match && (match[1]?.length ?? 0) <= level) {
            return index;
        }
    }
    return limit;
}
function isOrgTableLine(line) {
    const trimmed = line.trim();
    return trimmed.startsWith('|') && trimmed.endsWith('|');
}
function isOrgTableSeparator(line) {
    return /^\s*\|[-+|\s]+\|\s*$/.test(line);
}
function normalizeTableHeader(header) {
    return header
        .trim()
        .toLowerCase()
        .replace(/[\s_-]+/g, ' ');
}
function parseOrgTableLine(line) {
    const pipeIndices = [];
    for (let index = 0; index < line.length; index += 1) {
        if (line[index] === '|') {
            pipeIndices.push(index);
        }
    }
    if (pipeIndices.length < 2)
        return undefined;
    const values = [];
    const starts = [];
    const ends = [];
    for (let index = 0; index < pipeIndices.length - 1; index += 1) {
        const start = (pipeIndices[index] ?? 0) + 1;
        const end = pipeIndices[index + 1] ?? line.length;
        starts.push(start);
        ends.push(end);
        values.push(line.slice(start, end).trim());
    }
    return { values, starts, ends };
}
function replaceOrgTableCell(line, parsed, column, value) {
    const start = parsed.starts[column];
    const end = parsed.ends[column];
    if (start === undefined || end === undefined)
        return line;
    const original = line.slice(start, end);
    const leading = original.match(/^\s*/)?.[0] ?? '';
    const trailing = original.match(/\s*$/)?.[0] ?? '';
    return `${line.slice(0, start)}${leading}${value}${trailing}${line.slice(end)}`;
}
function escapeRegExp(value) {
    return value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}
// =============================================================================
// Formatting Helpers
// =============================================================================
/**
 * Formats a milestone to org-mode lines.
 */
function formatMilestone(milestone) {
    const lines = [];
    // Milestone header
    lines.push(`** ${milestone.id}: ${milestone.name}`);
    lines.push('   :PROPERTIES:');
    lines.push(`   :status: ${milestone.status}`);
    if (milestone.dependsOn !== undefined) {
        lines.push(`   :depends_on: ${milestone.dependsOn}`);
    }
    if (milestone.complexity !== undefined) {
        lines.push(`   :complexity: ${milestone.complexity}`);
    }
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
function formatDeliverable(deliverable) {
    const checkbox = deliverable.completed ? '[x]' : '[ ]';
    return `    - ${checkbox} ${deliverable.description}`;
}
/**
 * Formats a verification entry as YAML-like lines.
 */
function formatVerificationEntry(entry) {
    const lines = [];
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
function formatSourceFile(file) {
    return `    - ${file.path} - ${file.description}`;
}
/**
 * Formats a list of paths as org-mode links.
 */
function formatOrgLinks(paths) {
    return paths.map(path => `[[file:${path}][${getRefName(path)}]]`).join(', ');
}
/**
 * Extracts a display name from a file path.
 */
function getRefName(path) {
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
export function updateDocumentProperties(statusFile, updates) {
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
export function updateLastUpdated(statusFile) {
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
export function updateMilestone(statusFile, milestoneId, updates) {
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
export function markDeliverableCompleted(statusFile, milestoneId, deliverableIndex) {
    return {
        ...statusFile,
        milestones: statusFile.milestones.map(m => {
            if (m.id !== milestoneId)
                return m;
            return {
                ...m,
                deliverables: m.deliverables.map((d, i) => i === deliverableIndex ? { ...d, completed: true } : d),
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
export function updateVerificationStatus(statusFile, milestoneId, testName, status) {
    return {
        ...statusFile,
        milestones: statusFile.milestones.map(m => {
            if (m.id !== milestoneId)
                return m;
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
export function advanceToNextMilestone(statusFile) {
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
export function addOutstandingTask(statusFile, milestoneId, task) {
    return {
        ...statusFile,
        milestones: statusFile.milestones.map(m => {
            if (m.id !== milestoneId)
                return m;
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
export function removeOutstandingTask(statusFile, milestoneId, taskIndex) {
    return {
        ...statusFile,
        milestones: statusFile.milestones.map(m => {
            if (m.id !== milestoneId)
                return m;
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
export function addKeySourceFile(statusFile, milestoneId, file) {
    return {
        ...statusFile,
        milestones: statusFile.milestones.map(m => {
            if (m.id !== milestoneId)
                return m;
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
export function updateImplementationDetails(statusFile, milestoneId, details) {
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
export function appendImplementationDetails(statusFile, milestoneId, additionalDetails) {
    const milestone = statusFile.milestones.find(m => m.id === milestoneId);
    if (!milestone)
        return statusFile;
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
export function addDeliverable(statusFile, milestoneId, description) {
    return {
        ...statusFile,
        milestones: statusFile.milestones.map(m => {
            if (m.id !== milestoneId)
                return m;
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
export function addVerificationEntry(statusFile, milestoneId, entry) {
    return {
        ...statusFile,
        milestones: statusFile.milestones.map(m => {
            if (m.id !== milestoneId)
                return m;
            return {
                ...m,
                verification: [...m.verification, entry],
            };
        }),
    };
}
//# sourceMappingURL=writer.js.map