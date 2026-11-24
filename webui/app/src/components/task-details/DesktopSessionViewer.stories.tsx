/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for DesktopSessionViewer.
 *
 * Demonstrates desktop session viewing with various states.
 *
 * Stories: ActiveSession, WithAccessibilityTree, Completed, NoScreenshot
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { DesktopSessionViewer } from './DesktopSessionViewer';
import type { DesktopSessionData } from './DesktopSessionViewer';
import type { AccessibilityNode } from '~/viewmodel/computer-use-vm';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/DesktopSessionViewer',
  component: DesktopSessionViewer,

  decorators: [
    (Story: () => any) => (
      <div class="w-[900px] p-6 bg-surface-section">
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
} satisfies Meta<typeof DesktopSessionViewer>;

type Story = StoryObj<typeof DesktopSessionViewer>;

// =============================================================================
// Fixtures
// =============================================================================

/**
 * A stand-in screenshot at the tree's 1920 x 1080 screen size, drawn inline
 * (no network): an editor's toolbar, side bar and editor area.
 */
function mockScreenshot(label: string): string {
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="1920" height="1080" viewBox="0 0 1920 1080">
<rect width="1920" height="1080" fill="#1e1e1e"/>
<rect width="1920" height="40" fill="#323233"/>
<g fill="#cccccc" font-family="sans-serif" font-size="18"><text x="22" y="27">File</text><text x="92" y="27">Edit</text><text x="162" y="27">View</text></g>
<rect y="40" width="250" height="1040" fill="#252526"/>
<g fill="#cccccc" font-family="monospace" font-size="16"><text x="16" y="66">src/</text><text x="36" y="88">main.ts</text></g>
<text x="1085" y="560" fill="#8a8a8a" font-family="sans-serif" font-size="40" text-anchor="middle">${label}</text>
</svg>`;
  return `data:image/svg+xml;utf8,${encodeURIComponent(svg)}`;
}

const activeSession: DesktopSessionData = {
  id: 'ds-1',
  sessionId: 's-1',
  platform: 'linux',
  status: 'active',
  screenshotUrl: mockScreenshot('VS Code editor'),
  currentApp: 'Visual Studio Code',
  startedAt: '2026-04-16T10:00:00Z',
};

const completedSession: DesktopSessionData = {
  id: 'ds-2',
  sessionId: 's-2',
  platform: 'macos',
  status: 'completed',
  screenshotUrl: mockScreenshot('Session complete'),
  currentApp: 'Terminal',
  startedAt: '2026-04-16T09:00:00Z',
};

const noScreenshotSession: DesktopSessionData = {
  id: 'ds-3',
  sessionId: 's-3',
  platform: 'windows',
  status: 'paused',
  startedAt: '2026-04-16T11:00:00Z',
};

const sampleTree: AccessibilityNode = {
  id: 'win-1',
  role: 'window',
  name: 'Visual Studio Code',
  bounds: { x: 0, y: 0, width: 1920, height: 1080 },
  children: [
    {
      id: 'toolbar-1',
      role: 'toolbar',
      name: 'Main Toolbar',
      bounds: { x: 0, y: 0, width: 1920, height: 40 },
      children: [
        {
          id: 'btn-file',
          role: 'button',
          name: 'File',
          bounds: { x: 10, y: 5, width: 60, height: 30 },
        },
        {
          id: 'btn-edit',
          role: 'button',
          name: 'Edit',
          bounds: { x: 80, y: 5, width: 60, height: 30 },
        },
        {
          id: 'btn-view',
          role: 'button',
          name: 'View',
          bounds: { x: 150, y: 5, width: 60, height: 30 },
        },
      ],
    },
    {
      id: 'sidebar-1',
      role: 'group',
      name: 'Side Bar',
      bounds: { x: 0, y: 40, width: 250, height: 1040 },
      children: [
        {
          id: 'tree-1',
          role: 'list',
          name: 'File Explorer',
          bounds: { x: 0, y: 40, width: 250, height: 500 },
          children: [
            {
              id: 'item-src',
              role: 'list-item',
              name: 'src/',
              bounds: { x: 10, y: 50, width: 230, height: 22 },
            },
            {
              id: 'item-main',
              role: 'list-item',
              name: 'main.ts',
              bounds: { x: 30, y: 72, width: 210, height: 22 },
            },
          ],
        },
      ],
    },
    {
      id: 'editor-1',
      role: 'text-field',
      name: 'Editor',
      value: 'main.ts',
      bounds: { x: 250, y: 40, width: 1670, height: 1040 },
    },
  ],
};

// =============================================================================
// Stories
// =============================================================================

/**
 * Active session with screenshot and current app displayed.
 */
export const ActiveSession: Story = {
  render: () => <DesktopSessionViewer session={activeSession} />,
};

/**
 * Active session with full accessibility tree overlay and tree view.
 */
export const WithAccessibilityTree: Story = {
  render: () => <DesktopSessionViewer session={activeSession} accessibilityTree={sampleTree} />,
};

/**
 * Completed session in a finished state.
 */
export const Completed: Story = {
  render: () => <DesktopSessionViewer session={completedSession} />,
};

/**
 * Paused session with no screenshot available.
 */
export const NoScreenshot: Story = {
  render: () => <DesktopSessionViewer session={noScreenshotSession} />,
};
