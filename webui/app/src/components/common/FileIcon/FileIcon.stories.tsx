/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for FileIcon component (M14).
 *
 * These stories render FileIcon directly with hardcoded props.
 * Each story exercises a specific file type or size variant.
 *
 * Categories covered:
 * - Programming languages
 * - Configuration files
 * - Markup files
 * - Media files
 * - Size variants
 * - Special files
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { FileIcon } from './FileIcon';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Common/FileIcon',
  component: FileIcon,

  decorators: [
    (Story: () => any) => (
      <div class="flex items-center gap-4 p-8 bg-gray-950">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof FileIcon>;

type Story = StoryObj<typeof FileIcon>;

// =============================================================================
// Helper Component for Display
// =============================================================================

function IconDisplay(props: { path: string; label?: string }) {
  return (
    <div class="flex flex-col items-center gap-2">
      <FileIcon path={props.path} size="md" />
      <span class="text-xs text-gray-500 font-mono">
        {props.label ?? props.path.split('/').pop()}
      </span>
    </div>
  );
}

// =============================================================================
// Stories
// =============================================================================

/**
 * Programming language file icons.
 */
export const ProgrammingLanguages: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path="app.ts" label=".ts" />
      <IconDisplay path="component.tsx" label=".tsx" />
      <IconDisplay path="script.js" label=".js" />
      <IconDisplay path="component.jsx" label=".jsx" />
      <IconDisplay path="main.rs" label=".rs" />
      <IconDisplay path="app.py" label=".py" />
      <IconDisplay path="main.go" label=".go" />
      <IconDisplay path="app.rb" label=".rb" />
      <IconDisplay path="Main.java" label=".java" />
      <IconDisplay path="main.c" label=".c" />
      <IconDisplay path="app.cpp" label=".cpp" />
    </div>
  ),
};

/**
 * Configuration file icons.
 */
export const ConfigurationFiles: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path="package.json" />
      <IconDisplay path="tsconfig.json" />
      <IconDisplay path="config.yaml" />
      <IconDisplay path="settings.yml" />
      <IconDisplay path="Cargo.toml" />
      <IconDisplay path="config.toml" />
      <IconDisplay path=".env" />
      <IconDisplay path=".env.local" />
    </div>
  ),
};

/**
 * Lock file icons.
 */
export const LockFiles: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path="package-lock.json" />
      <IconDisplay path="yarn.lock" />
      <IconDisplay path="pnpm-lock.yaml" />
      <IconDisplay path="Cargo.lock" />
    </div>
  ),
};

/**
 * Markup and documentation file icons.
 */
export const MarkupFiles: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path="README.md" />
      <IconDisplay path="index.html" />
      <IconDisplay path="styles.css" />
      <IconDisplay path="styles.scss" />
    </div>
  ),
};

/**
 * Shell and script file icons.
 */
export const ShellFiles: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path="script.sh" />
      <IconDisplay path="build.bash" />
      <IconDisplay path="init.zsh" />
    </div>
  ),
};

/**
 * Docker and container file icons.
 */
export const DockerFiles: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path="Dockerfile" />
      <IconDisplay path="docker-compose.yml" />
    </div>
  ),
};

/**
 * Git file icons.
 */
export const GitFiles: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path=".gitignore" />
      <IconDisplay path=".gitattributes" />
      <IconDisplay path=".gitmodules" />
    </div>
  ),
};

/**
 * Media file icons.
 */
export const MediaFiles: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path="photo.png" label=".png" />
      <IconDisplay path="photo.jpg" label=".jpg" />
      <IconDisplay path="icon.svg" label=".svg" />
      <IconDisplay path="video.mp4" label=".mp4" />
      <IconDisplay path="audio.mp3" label=".mp3" />
      <IconDisplay path="document.pdf" label=".pdf" />
    </div>
  ),
};

/**
 * Archive file icons.
 */
export const ArchiveFiles: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path="archive.zip" label=".zip" />
      <IconDisplay path="archive.tar" label=".tar" />
      <IconDisplay path="archive.gz" label=".gz" />
    </div>
  ),
};

/**
 * Size variants.
 */
export const SizeVariants: Story = {
  render: () => (
    <div class="flex items-end gap-8">
      <div class="flex flex-col items-center gap-2">
        <FileIcon path="app.ts" size="xs" />
        <span class="text-xs text-gray-500">xs</span>
      </div>
      <div class="flex flex-col items-center gap-2">
        <FileIcon path="app.ts" size="sm" />
        <span class="text-xs text-gray-500">sm</span>
      </div>
      <div class="flex flex-col items-center gap-2">
        <FileIcon path="app.ts" size="md" />
        <span class="text-xs text-gray-500">md</span>
      </div>
      <div class="flex flex-col items-center gap-2">
        <FileIcon path="app.ts" size="lg" />
        <span class="text-xs text-gray-500">lg</span>
      </div>
    </div>
  ),
};

/**
 * Unknown file types.
 */
export const UnknownTypes: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path="file.xyz" label=".xyz" />
      <IconDisplay path="data.custom" label=".custom" />
      <IconDisplay path="Makefile" />
    </div>
  ),
};

/**
 * File with full path.
 */
export const FullPath: Story = {
  render: () => (
    <div class="flex flex-wrap gap-8">
      <IconDisplay path="/home/user/project/src/components/App.tsx" label="App.tsx" />
      <IconDisplay path="src/lib/utils/helper.ts" label="helper.ts" />
      <IconDisplay path="../config/settings.json" label="settings.json" />
    </div>
  ),
};

/**
 * Inline with text.
 */
export const InlineWithText: Story = {
  render: () => (
    <div class="space-y-2">
      <div class="flex items-center gap-2 text-gray-300">
        <FileIcon path="app.ts" size="sm" />
        <span class="font-mono text-sm">src/app.ts</span>
      </div>
      <div class="flex items-center gap-2 text-gray-300">
        <FileIcon path="main.rs" size="sm" />
        <span class="font-mono text-sm">src/main.rs</span>
      </div>
      <div class="flex items-center gap-2 text-gray-300">
        <FileIcon path="config.json" size="sm" />
        <span class="font-mono text-sm">config.json</span>
      </div>
    </div>
  ),
};

/**
 * Nerd Font icons (requires Nerd Fonts installed).
 */
export const NerdFontIcons: Story = {
  render: () => (
    <div class="space-y-4">
      <p class="text-xs text-gray-500">
        Note: Requires Nerd Fonts to be installed to display correctly
      </p>
      <div class="flex flex-wrap gap-8">
        <div class="flex flex-col items-center gap-2">
          <FileIcon path="app.ts" size="md" useNerdFonts />
          <span class="text-xs text-gray-500">.ts</span>
        </div>
        <div class="flex flex-col items-center gap-2">
          <FileIcon path="main.rs" size="md" useNerdFonts />
          <span class="text-xs text-gray-500">.rs</span>
        </div>
        <div class="flex flex-col items-center gap-2">
          <FileIcon path="app.py" size="md" useNerdFonts />
          <span class="text-xs text-gray-500">.py</span>
        </div>
      </div>
    </div>
  ),
};
