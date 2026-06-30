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
import * as fs from 'node:fs/promises';
import * as path from 'node:path';
import { parse } from 'orga';
import { StatusFileParseError } from './types.js';
// =============================================================================
// Type Guards
// =============================================================================
function isSection(node) {
    return node.type === 'section';
}
function isHeadline(node) {
    return node.type === 'headline';
}
function isText(node) {
    return node.type === 'text';
}
function isList(node) {
    return node.type === 'list';
}
function isListItem(node) {
    return node.type === 'list.item';
}
function isCheckbox(node) {
    return node.type === 'list.item.checkbox';
}
function isLinkPath(node) {
    return node.type === 'link.path';
}
function _isLink(node) {
    return node.type === 'link';
}
function isParagraph(node) {
    return node.type === 'paragraph';
}
// =============================================================================
// AST Helper Functions
// =============================================================================
/**
 * Gets the text content of a headline node.
 */
function getHeadlineText(headline) {
    const textParts = [];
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
function findSectionByHeadline(sections, headlineText, caseSensitive = false) {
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
function getSectionChildren(node) {
    return (node.children ?? []).filter(isSection);
}
/**
 * Finds all lists in a node's children (non-recursive, just immediate content).
 */
function findLists(node) {
    const lists = [];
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
function extractTextContent(node) {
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
function getListItemText(item) {
    const textParts = [];
    for (const child of item.children ?? []) {
        if (isText(child)) {
            textParts.push(child.value);
        }
        else if (child.type === 'newline') {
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
function getCheckboxState(item) {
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
function extractParagraphContent(section) {
    const paragraphTexts = [];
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
function parseOrgLinks(text) {
    const links = [];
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
function parseMilestoneHeading(headlineText) {
    const match = headlineText.match(MILESTONE_HEADLINE_RE);
    if (!match)
        return undefined;
    const [, id, name] = match;
    if (!id || !name)
        return undefined;
    return { id, name: name.trim() };
}
function asMilestoneStatus(status) {
    const leading = (status ?? 'planned').trim().split(/\s+/)[0] ?? 'planned';
    return leading;
}
function sectionRawContent(content, section) {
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
function parseOrgTableRows(rawSection) {
    const rows = [];
    for (const line of rawSection.split(/\r?\n/)) {
        const trimmed = line.trim();
        if (!trimmed.startsWith('|') || !trimmed.endsWith('|'))
            continue;
        if (/^\|[-+|\s]+\|$/.test(trimmed))
            continue;
        rows.push(trimmed
            .slice(1, -1)
            .split('|')
            .map(cell => cell.trim()));
    }
    return rows;
}
function normalizeHeader(header) {
    return header
        .trim()
        .toLowerCase()
        .replace(/[\s_-]+/g, ' ');
}
function extractPageTarget(rawPage) {
    const linkedTarget = parseOrgLinks(rawPage)[0] ?? rawPage;
    return (linkedTarget
        .trim()
        .replace(/^file:/, '')
        .split('::')[0]
        ?.split('#')[0]
        ?.trim() ?? '');
}
function resolveWikiPagePath(rootPath, rawPage) {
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
function parseMilestoneStubEntries(milestonesSection, rootPath) {
    if (!milestonesSection)
        return [];
    const entries = [];
    for (const milestoneSection of getSectionChildren(milestonesSection)) {
        const headline = milestoneSection.children?.find(isHeadline);
        if (!headline)
            continue;
        const parsed = parseMilestoneHeading(getHeadlineText(headline));
        if (!parsed)
            continue;
        const props = milestoneSection.properties ?? {};
        const page = props['milestone_file'] ?? '';
        if (!page)
            continue;
        entries.push({
            id: parsed.id,
            title: parsed.name,
            status: asMilestoneStatus(props['status']),
            dependsOn: props['depends_on'] ?? '',
            page,
            pagePath: resolveWikiPagePath(rootPath, page),
        });
    }
    return entries;
}
function parseMilestoneIndexEntries(indexSection, content, rootPath) {
    if (!indexSection)
        return [];
    const rows = parseOrgTableRows(sectionRawContent(content, indexSection));
    if (rows.length === 0)
        return [];
    const headers = rows[0] ?? [];
    const headerIndex = new Map(headers.map((header, index) => [normalizeHeader(header), index]));
    const idIndex = headerIndex.get('milestone');
    const titleIndex = headerIndex.get('title');
    const statusIndex = headerIndex.get('status');
    const dependsIndex = headerIndex.get('depends on');
    const pageIndex = headerIndex.get('page');
    if (idIndex === undefined ||
        titleIndex === undefined ||
        statusIndex === undefined ||
        dependsIndex === undefined ||
        pageIndex === undefined) {
        throw new StatusFileParseError('* Milestone Index must contain Milestone, Title, Status, Depends on, and Page columns', indexSection.position?.start.line);
    }
    const entries = [];
    for (const row of rows.slice(1)) {
        const id = row[idIndex]?.trim() ?? '';
        if (!id)
            continue;
        const page = row[pageIndex]?.trim() ?? '';
        entries.push({
            id,
            title: row[titleIndex]?.trim() ?? '',
            status: asMilestoneStatus(row[statusIndex]),
            dependsOn: row[dependsIndex]?.trim() ?? '',
            page,
            pagePath: resolveWikiPagePath(rootPath, page),
        });
    }
    return entries;
}
function parseMilestoneIndexAsStubs(indexSection, content) {
    const rows = parseOrgTableRows(sectionRawContent(content, indexSection));
    if (rows.length === 0)
        return [];
    const headers = rows[0] ?? [];
    const headerIndex = new Map(headers.map((header, index) => [normalizeHeader(header), index]));
    const idIndex = headerIndex.get('milestone');
    const titleIndex = headerIndex.get('title');
    const statusIndex = headerIndex.get('status');
    const dependsIndex = headerIndex.get('depends on');
    if (idIndex === undefined || titleIndex === undefined || statusIndex === undefined) {
        return [];
    }
    return rows.slice(1).flatMap(row => {
        const id = row[idIndex]?.trim() ?? '';
        if (!id)
            return [];
        const milestone = {
            id,
            name: row[titleIndex]?.trim() ?? '',
            status: asMilestoneStatus(row[statusIndex]),
            deliverables: [],
            verification: [],
            implementationDetails: '',
            keySourceFiles: [],
            outstandingTasks: [],
        };
        if (dependsIndex !== undefined && row[dependsIndex]) {
            milestone.dependsOn = row[dependsIndex].trim();
        }
        return [milestone];
    });
}
/**
 * Extracts link paths from a node and its children recursively.
 */
function extractLinkPaths(node) {
    const paths = [];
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
export function parseStatusFile(content) {
    const { title, topLevelSections } = parseDocument(content);
    const documentSection = findSectionByHeadline(topLevelSections, 'Document');
    const introductionSection = findSectionByHeadline(topLevelSections, 'Introduction');
    const milestoneContentSection = findSectionByHeadline(topLevelSections, 'Milestone Content');
    const milestonesSection = findSectionByHeadline(topLevelSections, 'Milestones');
    const milestoneIndexSection = findSectionByHeadline(topLevelSections, 'Milestone Index');
    const milestones = parseMilestonesForDocument(content, milestonesSection, milestoneContentSection, milestoneIndexSection);
    if (!documentSection && !milestoneContentSection) {
        throw new StatusFileParseError('Missing * Document section');
    }
    if (!introductionSection && !milestoneContentSection) {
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
    let references;
    if (referencesSection) {
        references = parseReferencesSection(referencesSection);
    }
    const result = {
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
function parseDocument(content) {
    const ast = parse(sanitizeOrgForParser(content));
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
function sanitizeOrgForParser(content) {
    let relevantListSectionLevel;
    const preserveLineNumbers = /^\*+\s+Milestone Index\s*$/m.test(content);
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
            }
            else if (relevantListSectionLevel !== undefined && level <= relevantListSectionLevel) {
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
        .filter((line) => line !== undefined)
        .join('\n');
}
function isOrgTableLine(line) {
    const trimmed = line.trim();
    return trimmed.startsWith('|') && trimmed.endsWith('|');
}
function parseMilestonesForDocument(content, milestonesSection, milestoneContentSection, milestoneIndexSection) {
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
    throw new StatusFileParseError('Missing * Milestones section');
}
/**
 * Parses the Document section.
 */
function parseDocumentSection(section) {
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
function parseIntroductionSection(section) {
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
function parseMilestonesSection(section) {
    const milestones = [];
    const milestoneSections = getSectionChildren(section);
    for (const milestoneSection of milestoneSections) {
        const headline = milestoneSection.children?.find(isHeadline);
        if (!headline)
            continue;
        const headlineText = getHeadlineText(headline);
        const parsedHeading = parseMilestoneHeading(headlineText);
        if (!parsedHeading)
            continue;
        const props = milestoneSection.properties ?? {};
        const status = asMilestoneStatus(props['status']);
        // Parse milestone subsections
        const subsections = getSectionChildren(milestoneSection);
        let deliverables = [];
        let verification = [];
        let implementationDetails = '';
        let keySourceFiles = [];
        let outstandingTasks = [];
        for (const subsection of subsections) {
            const subHeadline = subsection.children?.find(isHeadline);
            if (!subHeadline)
                continue;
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
        const milestone = {
            id: parsedHeading.id,
            name: parsedHeading.name,
            status: status,
            deliverables,
            verification,
            implementationDetails,
            keySourceFiles,
            outstandingTasks,
        };
        if (props['depends_on']) {
            milestone.dependsOn = props['depends_on'];
        }
        milestones.push(milestone);
    }
    return milestones;
}
/**
 * Parses deliverables from a Deliverables subsection.
 */
function parseDeliverables(section) {
    const deliverables = [];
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
function createVerificationEntry(testName, description, status, file) {
    const entry = {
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
function parseVerification(section) {
    const entries = [];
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
function parseVerificationEntry(text) {
    const lines = text.split('\n');
    let testName;
    let description;
    let status;
    let file;
    for (const line of lines) {
        const trimmed = line.trim();
        // Skip comments
        if (trimmed.startsWith(';;'))
            continue;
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
                    status = value?.trim();
                    break;
                case 'file':
                    file = value?.trim();
                    break;
            }
        }
    }
    if (!testName)
        return null;
    return createVerificationEntry(testName, description ?? '', status ?? 'pending', file);
}
/**
 * Parses key source files from a Key Source Files subsection.
 * Format: - path/to/file - Description
 */
function parseSourceFiles(section) {
    const files = [];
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
function parseOutstandingTasks(section) {
    const tasks = [];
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
function parseReferencesSection(section) {
    const refs = [];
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
export async function parseStatusFileFromPath(filePath) {
    const stat = await fs.stat(filePath);
    if (stat.isDirectory()) {
        return parseSplitMilestoneDirectory(filePath);
    }
    const content = await fs.readFile(filePath, 'utf-8');
    const statusFile = parseStatusFile(content);
    const rootPath = path.resolve(filePath);
    const { topLevelSections } = parseDocument(content);
    const milestonesSection = findSectionByHeadline(topLevelSections, 'Milestones');
    const stubEntries = parseMilestoneStubEntries(milestonesSection, rootPath);
    const wikiEntries = stubEntries.length > 0
        ? stubEntries
        : parseMilestoneIndexEntries(findSectionByHeadline(topLevelSections, 'Milestone Index'), content, rootPath);
    if (wikiEntries.length === 0) {
        return statusFile;
    }
    const milestones = [];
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
async function parseSplitMilestoneDirectory(dirPath) {
    const rootPath = path.resolve(dirPath);
    const pagePaths = await collectMilestonePagePaths(rootPath);
    const entries = [];
    for (const pagePath of pagePaths) {
        const entry = await parseSplitMilestoneDirectoryEntry(rootPath, pagePath);
        if (entry) {
            entries.push(entry);
        }
    }
    if (entries.length === 0) {
        throw new StatusFileParseError(`No split milestone pages with milestone_order found in ${rootPath}`);
    }
    entries.sort((left, right) => {
        const order = (left.order ?? 0) - (right.order ?? 0);
        return order === 0 ? left.id.localeCompare(right.id) : order;
    });
    assertUniqueWikiEntries(entries, rootPath);
    const milestones = [];
    for (const entry of entries) {
        milestones.push(await parseMilestoneDetailPage(entry));
    }
    const currentMilestone = milestones.find(m => ['in_progress', 'partially_completed', 'planned', ''].includes(m.status))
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
async function collectMilestonePagePaths(dirPath) {
    const entries = await fs.readdir(dirPath, { withFileTypes: true });
    const paths = [];
    for (const entry of entries) {
        if (entry.name.startsWith('.'))
            continue;
        const entryPath = path.join(dirPath, entry.name);
        if (entry.isDirectory()) {
            paths.push(...(await collectMilestonePagePaths(entryPath)));
        }
        else if (entry.isFile() && entry.name.endsWith('.milestones.org')) {
            paths.push(entryPath);
        }
    }
    return paths.sort();
}
async function parseSplitMilestoneDirectoryEntry(rootPath, pagePath) {
    const content = await fs.readFile(pagePath, 'utf-8');
    const { topLevelSections } = parseDocument(content);
    const metadataSection = findSectionByHeadline(topLevelSections, 'Split Milestone Page') ??
        findSectionByHeadline(topLevelSections, 'Milestone Page') ??
        findSectionByHeadline(topLevelSections, 'Document');
    if (!metadataSection)
        return undefined;
    const props = metadataSection.properties ?? {};
    const id = props['milestone_id']?.trim();
    const orderRaw = props['milestone_order']?.trim();
    if (!id || !orderRaw)
        return undefined;
    if (!/^\d+$/.test(orderRaw)) {
        throw new StatusFileParseError(`Invalid milestone_order ${orderRaw} in ${pagePath}`);
    }
    const order = Number.parseInt(orderRaw, 10);
    const relativePage = path.relative(rootPath, pagePath);
    return {
        id,
        title: '',
        status: 'planned',
        dependsOn: '',
        page: relativePage,
        pagePath,
        order,
    };
}
function assertUniqueWikiEntries(entries, rootPath) {
    const seenIds = new Map();
    const seenOrders = new Map();
    for (const entry of entries) {
        const previousIdPath = seenIds.get(entry.id);
        if (previousIdPath) {
            throw new StatusFileParseError(`Duplicate milestone_id ${entry.id} in ${previousIdPath} and ${entry.pagePath}`);
        }
        seenIds.set(entry.id, entry.pagePath);
        if (entry.order !== undefined) {
            const previousOrderPath = seenOrders.get(entry.order);
            if (previousOrderPath) {
                throw new StatusFileParseError(`Duplicate milestone_order ${entry.order} in ${previousOrderPath} and ${entry.pagePath}`);
            }
            seenOrders.set(entry.order, entry.pagePath);
        }
    }
    if (entries.length === 0) {
        throw new StatusFileParseError(`No milestone entries found in ${rootPath}`);
    }
}
async function parseMilestoneDetailPage(entry) {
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
        throw new StatusFileParseError(`Expected exactly one detail milestone ${entry.id} in ${entry.pagePath}, found ${matching.length}`);
    }
    const milestone = matching[0];
    if (!milestone) {
        throw new StatusFileParseError(`Missing detail milestone ${entry.id} in ${entry.pagePath}`);
    }
    if (!milestone.dependsOn && entry.dependsOn) {
        return { ...milestone, dependsOn: entry.dependsOn };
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
export function getCurrentMilestone(statusFile) {
    const currentId = statusFile.document.currentMilestone;
    return statusFile.milestones.find(m => m.id === currentId);
}
/**
 * Gets the next milestone after the current one.
 *
 * @param statusFile - Parsed status file
 * @returns Next milestone or undefined if at the end
 */
export function getNextMilestone(statusFile) {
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
export function areAllDeliverablesCompleted(milestone) {
    return milestone.deliverables.every(d => d.completed);
}
/**
 * Checks if all verification tests are passing.
 *
 * @param milestone - Milestone to check
 * @returns true if all tests are passing
 */
export function areAllTestsPassing(milestone) {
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
export function isMilestoneReady(milestone) {
    return areAllDeliverablesCompleted(milestone) && areAllTestsPassing(milestone);
}
//# sourceMappingURL=parser.js.map