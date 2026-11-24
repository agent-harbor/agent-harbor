/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for FileContextSelectorPanel.
 *
 * This component follows MVVM and accepts pure props. The ViewModel is
 * created internally from these props. No context providers are needed.
 *
 * Features demonstrated:
 * - Fuzzy search with scoring
 * - Line range selection
 * - Markdown section selection
 * - Token impact preview
 * - File preview on hover
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { FileContextSelectorPanel } from '@agent-harbor/webui-shared/components/task-details/FileContextSelectorPanel';
import type {
  FileEntry,
  MarkdownSection,
} from '@agent-harbor/webui-shared/viewmodel/file-context-selector-vm';

export default {
  title: 'Components/TaskDetails/FileContextSelectorPanel',
  component: FileContextSelectorPanel,

  parameters: {
    layout: 'fullscreen',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: 'var(--surface-page)' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof FileContextSelectorPanel>;

type Story = StoryObj<typeof FileContextSelectorPanel>;

// Sample file entries for stories
const sampleFiles: FileEntry[] = [
  {
    path: 'src/main.ts',
    sizeBytes: 4000,
    lineCount: 100,
    content: '// Main entry point\nimport { app } from "./app";\n\napp.start();',
  },
  { path: 'src/app.ts', sizeBytes: 8000, lineCount: 200, content: undefined },
  { path: 'src/components/Button.tsx', sizeBytes: 2000, lineCount: 50, content: undefined },
  { path: 'src/components/Input.tsx', sizeBytes: 2500, lineCount: 60, content: undefined },
  { path: 'src/components/Modal.tsx', sizeBytes: 3500, lineCount: 80, content: undefined },
  { path: 'src/utils/helpers.ts', sizeBytes: 1500, lineCount: 40, content: undefined },
  { path: 'src/utils/format.ts', sizeBytes: 1000, lineCount: 30, content: undefined },
  {
    path: 'README.md',
    sizeBytes: 5000,
    lineCount: 150,
    content:
      '# Project\n\n## Installation\nRun npm install.\n\n## Usage\nImport and use.\n\n## Contributing\nPRs welcome!',
  },
  { path: 'docs/GUIDE.md', sizeBytes: 12000, lineCount: 300, content: undefined },
  { path: 'docs/API.md', sizeBytes: 8000, lineCount: 200, content: undefined },
  { path: 'package.json', sizeBytes: 1000, lineCount: 30, content: undefined },
  { path: 'tsconfig.json', sizeBytes: 500, lineCount: 20, content: undefined },
  { path: '.eslintrc.json', sizeBytes: 800, lineCount: 25, content: undefined },
];

// Mock markdown section parser
const mockParseSections = (content: string): MarkdownSection[] => {
  const sections: MarkdownSection[] = [];
  const lines = content.split('\n');
  let currentSection: MarkdownSection | null = null;
  let currentLineNumber = 1;

  lines.forEach(line => {
    const match = line.match(/^(#{1,6})\s+(.+)$/);
    if (match) {
      if (currentSection) {
        currentSection.endLine = currentLineNumber - 1;
        sections.push(currentSection);
      }
      currentSection = {
        heading: match[2]!,
        level: match[1]!.length,
        startLine: currentLineNumber,
        endLine: lines.length,
        tokenCount: Math.floor(Math.random() * 200) + 50,
      };
    }
    currentLineNumber++;
  });

  if (currentSection) {
    sections.push(currentSection);
  }

  return sections;
};

// Mock file content loader
const mockLoadContent = async (filePath: string): Promise<string> => {
  // Simulate network delay
  await new Promise(resolve => setTimeout(resolve, 500));

  const file = sampleFiles.find(f => f.path === filePath);
  if (file?.content) {
    return file.content;
  }

  // Generate mock content
  return `// ${filePath}\n// Auto-generated content for preview\n\nexport const example = "hello world";`;
};

// Mock selection change handler
const mockOnSelectionChange = (selectedPaths: string[]) => {
  console.log('Selected files:', selectedPaths);
};

/**
 * Default state - shows the file selector modal.
 */
export const Default: Story = {
  args: {
    availableFiles: sampleFiles,
    onSelectionChange: mockOnSelectionChange,
    tokenEstimationFactor: 4,
    maxTokenBudget: 50000,
    onLoadFileContent: mockLoadContent,
    onParseMarkdownSections: mockParseSections,
    isOpen: true,
  },
};

/**
 * With limited token budget - shows warning colors.
 */
export const LimitedBudget: Story = {
  args: {
    availableFiles: sampleFiles,
    onSelectionChange: mockOnSelectionChange,
    tokenEstimationFactor: 4,
    maxTokenBudget: 5000, // Small budget to trigger warnings
    onLoadFileContent: mockLoadContent,
    onParseMarkdownSections: mockParseSections,
    isOpen: true,
  },
};

/**
 * Large file list - demonstrates performance with many files.
 */
export const LargeFileList: Story = {
  args: {
    availableFiles: [
      ...sampleFiles,
      ...Array.from(
        { length: 50 },
        (_, i): FileEntry => ({
          path: `src/generated/file${i}.ts`,
          sizeBytes: Math.floor(Math.random() * 5000) + 500,
          lineCount: Math.floor(Math.random() * 100) + 20,
          content: undefined,
        }),
      ),
    ],
    onSelectionChange: mockOnSelectionChange,
    tokenEstimationFactor: 4,
    maxTokenBudget: 100000,
    onLoadFileContent: mockLoadContent,
    onParseMarkdownSections: mockParseSections,
    isOpen: true,
  },
};

/**
 * Without token budget - no budget warnings shown.
 */
export const NoBudget: Story = {
  args: {
    availableFiles: sampleFiles,
    onSelectionChange: mockOnSelectionChange,
    tokenEstimationFactor: 4,
    // No maxTokenBudget
    onLoadFileContent: mockLoadContent,
    onParseMarkdownSections: mockParseSections,
    isOpen: true,
  },
};

/**
 * Closed state - modal not visible.
 */
export const Closed: Story = {
  args: {
    availableFiles: sampleFiles,
    onSelectionChange: mockOnSelectionChange,
    isOpen: false,
  },
};
