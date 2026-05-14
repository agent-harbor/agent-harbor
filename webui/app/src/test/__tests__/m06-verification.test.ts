/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6 WebUI View Component Creation Verification Tests
 *
 * This test suite verifies the requirements from the M0.6 milestone:
 * 1. storybook_all_card_variants - Verifies Storybook stories exist for all card variants
 * 2. verify_canonical_terms_in_docstrings - Verifies canonical terminology in docstrings
 *
 * **Canonical Terminology** (from specs/Public/Glossary.md):
 * - **Tool Invocation**: LLM-initiated tool call (thought, edited, read, deleted cards)
 * - **Shell Execution**: Shell command via ACP terminal/create (ran cards)
 * - **Process Execution**: Command-trace shim process (augments parent Shell Execution)
 * - **Activity Card**: Full card in the timeline representing an event
 * - **Activity Row**: Compact summary line in task list
 * - **Hero Card**: Active, currently-running Activity Card that can dock
 *
 * Pure Node.js tests - no browser or DOM required.
 */

import { describe, it, expect } from 'vitest';
import * as fs from 'node:fs';
import * as path from 'node:path';

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Gets the absolute path to the webui app src directory.
 */
function getSrcDir(): string {
  // This test file is at webui/app/src/test/__tests__/m06-verification.test.ts
  // So src is at webui/app/src
  return path.resolve(__dirname, '..', '..');
}

/**
 * Gets the absolute path to the shared WebUI package src directory.
 */
function getSharedSrcDir(): string {
  return path.resolve(getSrcDir(), '..', '..', 'shared', 'src');
}

/**
 * Recursively finds all files matching a pattern in a directory.
 *
 * @param dir - Directory to search
 * @param pattern - Regex pattern to match file names
 * @returns Array of absolute file paths
 */
function findFilesRecursive(dir: string, pattern: RegExp): string[] {
  const results: string[] = [];

  if (!fs.existsSync(dir)) {
    return results;
  }

  const entries = fs.readdirSync(dir, { withFileTypes: true });

  for (const entry of entries) {
    const fullPath = path.join(dir, entry.name);

    if (entry.isDirectory()) {
      // Skip node_modules and hidden directories
      if (!entry.name.startsWith('.') && entry.name !== 'node_modules') {
        results.push(...findFilesRecursive(fullPath, pattern));
      }
    } else if (pattern.test(entry.name)) {
      results.push(fullPath);
    }
  }

  return results;
}

/**
 * Reads a file and returns its content.
 *
 * @param filePath - Path to the file
 * @returns File content as string
 */
function readFile(filePath: string): string {
  return fs.readFileSync(filePath, 'utf-8');
}

function resolveSharedSubpath(subpath: string): string | undefined {
  const basePath = path.join(getSharedSrcDir(), subpath);
  const candidates = [
    basePath,
    `${basePath}.ts`,
    `${basePath}.tsx`,
    path.join(basePath, 'index.ts'),
    path.join(basePath, 'index.tsx'),
  ];

  return candidates.find(candidate => fs.existsSync(candidate));
}

function resolveSourcePath(filePath: string): string {
  if (!fs.existsSync(filePath)) {
    const relativeToAppSrc = path.relative(getSrcDir(), filePath);
    const sharedPath = path.join(getSharedSrcDir(), relativeToAppSrc);
    return resolveSharedSubpath(path.relative(getSharedSrcDir(), sharedPath)) ?? filePath;
  }

  const content = readFile(filePath);
  const sharedExport = content.match(
    /export\s+(?:type\s+)?\*\s+from\s+['"]@agent-harbor\/webui-shared\/([^'"]+)['"]/,
  );

  if (!sharedExport?.[1]) {
    return filePath;
  }

  return resolveSharedSubpath(sharedExport[1]) ?? filePath;
}

function sourceFileExists(filePath: string): boolean {
  return fs.existsSync(resolveSourcePath(filePath));
}

function readSourceFile(filePath: string): string {
  return readFile(resolveSourcePath(filePath));
}

// =============================================================================
// Storybook Card Variant Verification Tests
// =============================================================================

describe('M0.6: storybook_all_card_variants', () => {
  /**
   * List of all card types that should have Storybook stories.
   * Based on the card components in task-details/cards/
   */
  const REQUIRED_CARD_STORIES = [
    'ThoughtCard',
    'RanCard',
    'EditedCard',
    'ReadCard',
    'DeletedCard',
    'UserCard',
    'PlanCard',
    'TaskCompletedCard',
  ] as const;

  /**
   * Minimum required story variants for each card type.
   * These ensure comprehensive visual coverage.
   */
  const REQUIRED_STORY_VARIANTS: Record<string, string[]> = {
    ThoughtCard: ['SimpleText', 'WithBulletPoints', 'WithCodeBlock', 'Dimmed'],
    RanCard: ['Success', 'Failure', 'Running', 'Pipeline', 'Dimmed'],
    EditedCard: ['AdditionsOnly', 'DeletionsOnly', 'MixedChanges', 'MultipleFiles', 'Dimmed'],
    ReadCard: ['SingleFile', 'WithLineRange', 'MultipleFiles', 'Dimmed'],
    DeletedCard: ['SingleFile', 'MultipleFiles', 'Dimmed'],
    UserCard: ['TextConfirmed', 'TextUnconfirmed', 'AudioConfirmed', 'Dimmed'],
    PlanCard: ['AllPending', 'InProgress', 'AllCompleted', 'WithHighPriority', 'Dimmed'],
    TaskCompletedCard: ['SimpleSummary', 'WithBulletPoints', 'Dimmed'],
  };

  it('verifies all card types have Storybook story files', () => {
    const srcDir = getSrcDir();
    const cardsDir = path.join(srcDir, 'components', 'task-details', 'cards');
    const storyFiles = findFilesRecursive(cardsDir, /\.stories\.tsx$/);

    // Get base names without extension
    const storyBaseNames = storyFiles.map(f => path.basename(f, '.stories.tsx'));

    // Check each required card has a story file
    const missingStories: string[] = [];
    for (const cardName of REQUIRED_CARD_STORIES) {
      if (!storyBaseNames.includes(cardName)) {
        missingStories.push(cardName);
      }
    }

    expect(
      missingStories,
      `Missing Storybook stories for cards: ${missingStories.join(', ')}`,
    ).toHaveLength(0);
  });

  it('verifies each card story file exports required variants', () => {
    const srcDir = getSrcDir();
    const cardsDir = path.join(srcDir, 'components', 'task-details', 'cards');
    const missingVariants: { card: string; variants: string[] }[] = [];

    for (const cardName of REQUIRED_CARD_STORIES) {
      const storyPath = path.join(cardsDir, `${cardName}.stories.tsx`);

      if (!fs.existsSync(storyPath)) {
        // Already reported in previous test
        continue;
      }

      const content = readFile(storyPath);
      const requiredVariants = REQUIRED_STORY_VARIANTS[cardName] ?? [];
      const missingForCard: string[] = [];

      for (const variant of requiredVariants) {
        // Check for exported story constant (e.g., "export const SimpleText")
        const exportPattern = new RegExp(`export\\s+const\\s+${variant}\\s*[:=]`);
        if (!exportPattern.test(content)) {
          missingForCard.push(variant);
        }
      }

      if (missingForCard.length > 0) {
        missingVariants.push({ card: cardName, variants: missingForCard });
      }
    }

    if (missingVariants.length > 0) {
      const details = missingVariants.map(m => `${m.card}: ${m.variants.join(', ')}`).join('\n  ');
      expect.fail(`Missing required story variants:\n  ${details}`);
    }
  });

  it('verifies story files use dark background consistent with design system', () => {
    const srcDir = getSrcDir();
    const cardsDir = path.join(srcDir, 'components', 'task-details', 'cards');
    const storyFiles = findFilesRecursive(cardsDir, /\.stories\.tsx$/);

    const filesWithoutDarkBg: string[] = [];

    for (const storyFile of storyFiles) {
      const content = readFile(storyFile);

      // Check for dark background configuration
      // Should have bg-surface-page (semantic token) or bg-gray-950 / #030712 (legacy)
      const hasDarkBgDecorator =
        /bg-surface-page/.test(content) || /bg-gray-950/.test(content) || /#030712/.test(content);
      const hasDarkBgParameter = /default:\s*['"]dark['"]/.test(content);

      if (!hasDarkBgDecorator && !hasDarkBgParameter) {
        filesWithoutDarkBg.push(path.basename(storyFile));
      }
    }

    expect(
      filesWithoutDarkBg,
      `Story files missing dark background styling: ${filesWithoutDarkBg.join(', ')}`,
    ).toHaveLength(0);
  });

  it('verifies story files have consistent meta configuration', () => {
    const srcDir = getSrcDir();
    const cardsDir = path.join(srcDir, 'components', 'task-details', 'cards');
    const storyFiles = findFilesRecursive(cardsDir, /\.stories\.tsx$/);

    const issueFiles: { file: string; issues: string[] }[] = [];

    for (const storyFile of storyFiles) {
      const content = readFile(storyFile);
      const issues: string[] = [];

      // Check for required meta elements
      if (!/title:\s*['"]Task Details\/Cards\//.test(content)) {
        issues.push('Missing proper title under Task Details/Cards/');
      }

      if (!/component:\s+\w+Card/.test(content)) {
        issues.push('Missing component reference');
      }

      if (!/decorators:\s*\[/.test(content)) {
        issues.push('Missing decorators array');
      }

      if (!/parameters:\s*\{/.test(content)) {
        issues.push('Missing parameters object');
      }

      if (issues.length > 0) {
        issueFiles.push({ file: path.basename(storyFile), issues });
      }
    }

    if (issueFiles.length > 0) {
      const details = issueFiles.map(f => `${f.file}: ${f.issues.join(', ')}`).join('\n  ');
      expect.fail(`Story files with configuration issues:\n  ${details}`);
    }
  });

  it('verifies total story count meets minimum threshold', () => {
    const srcDir = getSrcDir();
    const cardsDir = path.join(srcDir, 'components', 'task-details', 'cards');
    const storyFiles = findFilesRecursive(cardsDir, /\.stories\.tsx$/);

    let totalStories = 0;

    for (const storyFile of storyFiles) {
      const content = readFile(storyFile);
      // Count exported story constants
      const storyMatches = content.match(/export\s+const\s+\w+:\s*Story\b/g);
      totalStories += storyMatches?.length ?? 0;
    }

    // Minimum threshold based on REQUIRED_STORY_VARIANTS
    const minimumStories = Object.values(REQUIRED_STORY_VARIANTS).flat().length;

    expect(
      totalStories,
      `Total story count (${totalStories}) should meet minimum threshold (${minimumStories})`,
    ).toBeGreaterThanOrEqual(minimumStories);
  });
});

// =============================================================================
// Canonical Terminology Verification Tests
// =============================================================================

describe('M0.6: verify_canonical_terms_in_docstrings', () => {
  /**
   * Canonical terms that should appear in ViewModel docstrings.
   * Based on specs/Public/Glossary.md
   */
  const CANONICAL_TERMS = {
    // Required canonical terms (must appear)
    required: [
      'Activity Card',
      'ActivityCard',
      // At least one of the execution kinds should be documented
    ],
    // Execution kind terms (at least one should appear)
    executionKinds: ['Tool Invocation', 'ToolInvocation', 'Shell Execution', 'ShellExecution'],
    // Legacy terms that should NOT be used without canonical context
    legacy: [
      // These should ideally be accompanied by canonical terms
      // 'sandbox command', // Legacy - should use "Shell Execution"
    ],
  };

  /**
   * ViewModel files that should contain canonical terminology documentation.
   */
  const VIEWMODEL_FILES = [
    'activity-timeline-vm.ts',
    'activity-card-vm.ts',
    'hero-card-vm.ts',
    'instructions-card-vm.ts',
  ];

  it('verifies ActivityTimelineVM uses canonical Activity Card terminology', () => {
    const srcDir = getSrcDir();
    const vmPath = path.join(srcDir, 'viewmodel', 'activity-timeline-vm.ts');

    expect(sourceFileExists(vmPath), `ActivityTimelineVM file should exist at ${vmPath}`).toBe(
      true,
    );

    const content = readSourceFile(vmPath);

    // Check for canonical term "ActivityCard" in type definitions or comments
    const hasActivityCard = /ActivityCard/i.test(content);
    const hasActivityCardDocs = /\*\s*.*Activity\s*Card/i.test(content);

    expect(
      hasActivityCard || hasActivityCardDocs,
      'ActivityTimelineVM should reference Activity Card terminology',
    ).toBe(true);
  });

  it('verifies ActivityCardVM documents execution kinds', () => {
    const srcDir = getSrcDir();
    const vmPath = path.join(srcDir, 'viewmodel', 'activity-card-vm.ts');

    expect(sourceFileExists(vmPath), `ActivityCardVM file should exist at ${vmPath}`).toBe(true);

    const content = readSourceFile(vmPath);

    // Check for at least one execution kind term
    const hasExecutionKind = CANONICAL_TERMS.executionKinds.some(
      term =>
        content.includes(term) ||
        content.toLowerCase().includes(term.toLowerCase().replace(' ', '')),
    );

    // Also check for ExecutionKind type which is the canonical enum
    const hasExecutionKindType = /ExecutionKind/i.test(content);

    expect(
      hasExecutionKind || hasExecutionKindType,
      `ActivityCardVM should document execution kinds (Tool Invocation, Shell Execution, etc.)`,
    ).toBe(true);
  });

  it('verifies ViewModel files have comprehensive docstrings', () => {
    const srcDir = getSrcDir();
    const vmDir = path.join(srcDir, 'viewmodel');

    const filesWithoutDocs: string[] = [];

    for (const vmFile of VIEWMODEL_FILES) {
      const vmPath = path.join(vmDir, vmFile);

      if (!sourceFileExists(vmPath)) {
        // File doesn't exist, skip (will be caught by other tests)
        continue;
      }

      const content = readSourceFile(vmPath);

      // Check for file-level JSDoc comment (at the top of the file)
      const hasFileDocstring = /^\/\*\*\s*\n\s*\*\s+Copyright/m.test(content);

      // Check for meaningful documentation (not just copyright)
      const hasSubstantiveDoc =
        /\*\s+(?:This|The|A|An)\s+\w+/.test(content) || // Descriptive text
        /@(?:description|see|example)/.test(content); // JSDoc tags

      if (!hasFileDocstring || !hasSubstantiveDoc) {
        filesWithoutDocs.push(vmFile);
      }
    }

    expect(
      filesWithoutDocs,
      `ViewModel files missing comprehensive docstrings: ${filesWithoutDocs.join(', ')}`,
    ).toHaveLength(0);
  });

  it('verifies state types use canonical ActivityRow for compact summaries', () => {
    const srcDir = getSrcDir();
    const stateDir = path.join(srcDir, 'state');

    // Find activity-rows.ts file
    const activityRowsPath = path.join(stateDir, 'activity-rows.ts');

    if (!sourceFileExists(activityRowsPath)) {
      // File may not exist in this structure, check for alternative
      const stateFiles = findFilesRecursive(stateDir, /activity.*\.ts$/);
      expect(
        stateFiles.length,
        'Should have activity-related state files defining ActivityRow',
      ).toBeGreaterThan(0);
      return;
    }

    const content = readSourceFile(activityRowsPath);

    // Check for ActivityRow type definition
    const hasActivityRow = /(?:interface|type)\s+ActivityRow/.test(content);

    expect(
      hasActivityRow,
      'State files should define ActivityRow type for compact task list summaries',
    ).toBe(true);
  });

  it('verifies HeroCardVM documents docking behavior', () => {
    const srcDir = getSrcDir();
    const vmPath = path.join(srcDir, 'viewmodel', 'hero-card-vm.ts');

    expect(sourceFileExists(vmPath), `HeroCardVM file should exist at ${vmPath}`).toBe(true);

    const content = readSourceFile(vmPath);

    // Check for hero card documentation terms
    const hasHeroTerms =
      /hero/i.test(content) && (/dock/i.test(content) || /active/i.test(content));

    expect(hasHeroTerms, 'HeroCardVM should document hero card docking/active behavior').toBe(true);
  });

  it('verifies Glossary reference in key ViewModel files', () => {
    const srcDir = getSrcDir();
    const vmDir = path.join(srcDir, 'viewmodel');

    // At least one key ViewModel should reference the glossary
    const keyVMs = ['activity-timeline-vm.ts', 'activity-card-vm.ts'];
    let hasGlossaryRef = false;

    for (const vmFile of keyVMs) {
      const vmPath = path.join(vmDir, vmFile);

      if (!sourceFileExists(vmPath)) {
        continue;
      }

      const content = readSourceFile(vmPath);

      // Check for glossary reference in comments
      if (/Glossary/i.test(content) || /canonical\s+terminology/i.test(content)) {
        hasGlossaryRef = true;
        break;
      }
    }

    expect(
      hasGlossaryRef,
      'At least one key ViewModel should reference the Glossary for canonical terminology',
    ).toBe(true);
  });

  it('verifies canonical card type names in ActivityTimeline', () => {
    const srcDir = getSharedSrcDir();
    const timelinePath = path.join(srcDir, 'components', 'task-details', 'ActivityTimeline.tsx');

    expect(
      sourceFileExists(timelinePath),
      `Shared ActivityTimeline component should exist at ${timelinePath}`,
    ).toBe(true);

    const content = readSourceFile(timelinePath);

    // Check for canonical card type imports/usage
    const cardTypes = [
      'ThoughtCard',
      'RanCard',
      'EditedCard',
      'ReadCard',
      'DeletedCard',
      'UserCard',
      'TaskCompletedCard',
      'PlanCard',
    ];
    const missingCardTypes: string[] = [];

    for (const cardType of cardTypes) {
      if (!content.includes(cardType)) {
        missingCardTypes.push(cardType);
      }
    }

    expect(
      missingCardTypes,
      `Shared ActivityTimeline should import all card types: ${missingCardTypes.join(', ')}`,
    ).toHaveLength(0);
  });
});
