/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for FeatureMap — Visual dependency graph of features.
 *
 * Shows realistic feature maps for a "Figma clone" project at various
 * stages: early research, partially prioritized, implementation in progress.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { FeatureMap } from './FeatureMap';
import type { FeatureEntry } from '~/viewmodel/feature-map-vm';

// =============================================================================
// Mock Data: Figma Clone — Early Research (all proposed)
// =============================================================================

const earlyResearch: FeatureEntry[] = [
  {
    id: 'user-auth',
    name: 'User Authentication',
    description: 'Sign up, login, OAuth, password reset',
    status: 'proposed',
    priority: 'medium',
    complexity: 'medium',
    dependsOn: [],
  },
  {
    id: 'project-mgmt',
    name: 'Project Management',
    description: 'Create, list, share, delete projects',
    status: 'proposed',
    priority: 'medium',
    complexity: 'medium',
    dependsOn: ['user-auth'],
  },
  {
    id: 'canvas-engine',
    name: 'Canvas Rendering Engine',
    description: 'GPU-accelerated 2D canvas with pan/zoom',
    status: 'proposed',
    priority: 'medium',
    complexity: 'very_high',
    dependsOn: [],
  },
  {
    id: 'shape-tools',
    name: 'Shape Tools',
    description: 'Rectangle, ellipse, polygon, line, arrow',
    status: 'proposed',
    priority: 'medium',
    complexity: 'high',
    dependsOn: ['canvas-engine'],
  },
  {
    id: 'text-editing',
    name: 'Text Editing',
    description: 'Rich text with fonts, sizing, alignment',
    status: 'proposed',
    priority: 'medium',
    complexity: 'high',
    dependsOn: ['canvas-engine'],
  },
  {
    id: 'layer-mgmt',
    name: 'Layer Management',
    description: 'Z-ordering, groups, lock, visibility',
    status: 'proposed',
    priority: 'medium',
    complexity: 'medium',
    dependsOn: ['canvas-engine'],
  },
  {
    id: 'selection',
    name: 'Selection & Transform',
    description: 'Multi-select, resize, rotate, align',
    status: 'proposed',
    priority: 'medium',
    complexity: 'high',
    dependsOn: ['canvas-engine', 'shape-tools'],
  },
  {
    id: 'pen-tool',
    name: 'Pen Tool',
    description: 'Vector paths with bezier curves',
    status: 'proposed',
    priority: 'medium',
    complexity: 'very_high',
    dependsOn: ['canvas-engine'],
  },
  {
    id: 'components',
    name: 'Component System',
    description: 'Reusable components with overrides',
    status: 'proposed',
    priority: 'medium',
    complexity: 'very_high',
    dependsOn: ['layer-mgmt', 'shape-tools', 'text-editing'],
  },
  {
    id: 'export',
    name: 'Export Formats',
    description: 'PNG, SVG, PDF export with options',
    status: 'proposed',
    priority: 'medium',
    complexity: 'medium',
    dependsOn: ['canvas-engine'],
  },
  {
    id: 'collab',
    name: 'Real-Time Collaboration',
    description: 'Multi-cursor, conflict resolution, presence',
    status: 'proposed',
    priority: 'medium',
    complexity: 'very_high',
    dependsOn: ['canvas-engine', 'user-auth', 'project-mgmt'],
  },
  {
    id: 'comments',
    name: 'Comments & Annotations',
    description: 'Pin comments to canvas positions',
    status: 'proposed',
    priority: 'medium',
    complexity: 'medium',
    dependsOn: ['collab', 'user-auth'],
  },
  {
    id: 'version-history',
    name: 'Version History',
    description: 'Auto-save, named versions, restore',
    status: 'proposed',
    priority: 'medium',
    complexity: 'high',
    dependsOn: ['project-mgmt'],
  },
  {
    id: 'prototyping',
    name: 'Prototyping',
    description: 'Interactive prototypes with transitions',
    status: 'proposed',
    priority: 'medium',
    complexity: 'very_high',
    dependsOn: ['components', 'layer-mgmt'],
  },
  {
    id: 'design-tokens',
    name: 'Design Tokens',
    description: 'Colors, typography, spacing system',
    status: 'proposed',
    priority: 'medium',
    complexity: 'medium',
    dependsOn: ['components'],
  },
  {
    id: 'plugins',
    name: 'Plugin System',
    description: 'Third-party plugin API and marketplace',
    status: 'proposed',
    priority: 'medium',
    complexity: 'very_high',
    dependsOn: ['canvas-engine', 'components'],
  },
];

// =============================================================================
// Mock Data: After User Prioritization
// =============================================================================

const prioritized: FeatureEntry[] = [
  {
    id: 'user-auth',
    name: 'User Authentication',
    description: 'Sign up, login, OAuth, password reset',
    status: 'approved',
    priority: 'critical',
    complexity: 'medium',
    dependsOn: [],
    milestone: 'M1',
  },
  {
    id: 'project-mgmt',
    name: 'Project Management',
    description: 'Create, list, share, delete projects',
    status: 'approved',
    priority: 'critical',
    complexity: 'medium',
    dependsOn: ['user-auth'],
    milestone: 'M2',
  },
  {
    id: 'canvas-engine',
    name: 'Canvas Rendering Engine',
    description: 'GPU-accelerated 2D canvas',
    status: 'approved',
    priority: 'critical',
    complexity: 'very_high',
    dependsOn: [],
    milestone: 'M1',
  },
  {
    id: 'shape-tools',
    name: 'Shape Tools',
    description: 'Rectangle, ellipse, polygon, line, arrow',
    status: 'approved',
    priority: 'critical',
    complexity: 'high',
    dependsOn: ['canvas-engine'],
    milestone: 'M2',
  },
  {
    id: 'text-editing',
    name: 'Text Editing',
    description: 'Rich text with fonts, sizing, alignment',
    status: 'approved',
    priority: 'high',
    complexity: 'high',
    dependsOn: ['canvas-engine'],
    milestone: 'M3',
  },
  {
    id: 'layer-mgmt',
    name: 'Layer Management',
    description: 'Z-ordering, groups, lock, visibility',
    status: 'approved',
    priority: 'high',
    complexity: 'medium',
    dependsOn: ['canvas-engine'],
    milestone: 'M2',
  },
  {
    id: 'selection',
    name: 'Selection & Transform',
    description: 'Multi-select, resize, rotate, align',
    status: 'approved',
    priority: 'critical',
    complexity: 'high',
    dependsOn: ['canvas-engine', 'shape-tools'],
    milestone: 'M3',
  },
  {
    id: 'pen-tool',
    name: 'Pen Tool',
    description: 'Vector paths with bezier curves',
    status: 'approved',
    priority: 'medium',
    complexity: 'very_high',
    dependsOn: ['canvas-engine'],
    milestone: 'M4',
  },
  {
    id: 'components',
    name: 'Component System',
    description: 'Reusable components with overrides',
    status: 'approved',
    priority: 'high',
    complexity: 'very_high',
    dependsOn: ['layer-mgmt', 'shape-tools', 'text-editing'],
    milestone: 'M5',
  },
  {
    id: 'export',
    name: 'Export Formats',
    description: 'PNG, SVG, PDF export',
    status: 'approved',
    priority: 'high',
    complexity: 'medium',
    dependsOn: ['canvas-engine'],
    milestone: 'M3',
  },
  {
    id: 'collab',
    name: 'Real-Time Collaboration',
    description: 'Multi-cursor, CRDTs, presence',
    status: 'approved',
    priority: 'high',
    complexity: 'very_high',
    dependsOn: ['canvas-engine', 'user-auth', 'project-mgmt'],
    milestone: 'M6',
  },
  {
    id: 'comments',
    name: 'Comments & Annotations',
    description: 'Pin comments to canvas',
    status: 'approved',
    priority: 'medium',
    complexity: 'medium',
    dependsOn: ['collab', 'user-auth'],
  },
  {
    id: 'version-history',
    name: 'Version History',
    description: 'Auto-save, named versions',
    status: 'approved',
    priority: 'medium',
    complexity: 'high',
    dependsOn: ['project-mgmt'],
    milestone: 'M4',
  },
  {
    id: 'prototyping',
    name: 'Prototyping',
    description: 'Interactive prototypes',
    status: 'approved',
    priority: 'low',
    complexity: 'very_high',
    dependsOn: ['components', 'layer-mgmt'],
  },
  {
    id: 'design-tokens',
    name: 'Design Tokens',
    description: 'Colors, typography, spacing',
    status: 'approved',
    priority: 'medium',
    complexity: 'medium',
    dependsOn: ['components'],
  },
  {
    id: 'plugins',
    name: 'Plugin System',
    description: 'Third-party plugin API',
    status: 'deferred',
    priority: 'deferred',
    complexity: 'very_high',
    dependsOn: ['canvas-engine', 'components'],
  },
];

// =============================================================================
// Mock Data: Implementation In Progress
// =============================================================================

const inProgress: FeatureEntry[] = [
  {
    id: 'user-auth',
    name: 'User Authentication',
    description: 'Sign up, login, OAuth',
    status: 'completed',
    priority: 'critical',
    complexity: 'medium',
    dependsOn: [],
    milestone: 'M1',
    acceptanceCriteria: [
      'Email/password login',
      'OAuth with Google/GitHub',
      'Password reset flow',
      'Session management',
    ],
  },
  {
    id: 'canvas-engine',
    name: 'Canvas Rendering Engine',
    description: 'GPU-accelerated 2D canvas',
    status: 'completed',
    priority: 'critical',
    complexity: 'very_high',
    dependsOn: [],
    milestone: 'M1',
    acceptanceCriteria: [
      'WebGL rendering',
      '60fps pan/zoom',
      'Infinite canvas',
      'Device pixel ratio support',
    ],
  },
  {
    id: 'project-mgmt',
    name: 'Project Management',
    description: 'Create, list, share projects',
    status: 'completed',
    priority: 'critical',
    complexity: 'medium',
    dependsOn: ['user-auth'],
    milestone: 'M2',
  },
  {
    id: 'shape-tools',
    name: 'Shape Tools',
    description: 'Rectangle, ellipse, polygon, line',
    status: 'completed',
    priority: 'critical',
    complexity: 'high',
    dependsOn: ['canvas-engine'],
    milestone: 'M2',
  },
  {
    id: 'layer-mgmt',
    name: 'Layer Management',
    description: 'Z-ordering, groups, lock',
    status: 'completed',
    priority: 'high',
    complexity: 'medium',
    dependsOn: ['canvas-engine'],
    milestone: 'M2',
  },
  {
    id: 'selection',
    name: 'Selection & Transform',
    description: 'Multi-select, resize, rotate',
    status: 'in_progress',
    priority: 'critical',
    complexity: 'high',
    dependsOn: ['canvas-engine', 'shape-tools'],
    milestone: 'M3',
  },
  {
    id: 'text-editing',
    name: 'Text Editing',
    description: 'Rich text with fonts',
    status: 'in_progress',
    priority: 'high',
    complexity: 'high',
    dependsOn: ['canvas-engine'],
    milestone: 'M3',
  },
  {
    id: 'export',
    name: 'Export Formats',
    description: 'PNG, SVG, PDF export',
    status: 'in_progress',
    priority: 'high',
    complexity: 'medium',
    dependsOn: ['canvas-engine'],
    milestone: 'M3',
  },
  {
    id: 'pen-tool',
    name: 'Pen Tool',
    description: 'Vector paths with bezier curves',
    status: 'approved',
    priority: 'medium',
    complexity: 'very_high',
    dependsOn: ['canvas-engine'],
    milestone: 'M4',
  },
  {
    id: 'version-history',
    name: 'Version History',
    description: 'Auto-save, named versions',
    status: 'approved',
    priority: 'medium',
    complexity: 'high',
    dependsOn: ['project-mgmt'],
    milestone: 'M4',
  },
  {
    id: 'components',
    name: 'Component System',
    description: 'Reusable components',
    status: 'approved',
    priority: 'high',
    complexity: 'very_high',
    dependsOn: ['layer-mgmt', 'shape-tools', 'text-editing'],
    milestone: 'M5',
  },
  {
    id: 'collab',
    name: 'Real-Time Collaboration',
    description: 'Multi-cursor, CRDTs',
    status: 'approved',
    priority: 'high',
    complexity: 'very_high',
    dependsOn: ['canvas-engine', 'user-auth', 'project-mgmt'],
    milestone: 'M6',
  },
  {
    id: 'comments',
    name: 'Comments & Annotations',
    description: 'Pin comments to canvas',
    status: 'approved',
    priority: 'medium',
    complexity: 'medium',
    dependsOn: ['collab', 'user-auth'],
  },
  {
    id: 'prototyping',
    name: 'Prototyping',
    description: 'Interactive prototypes',
    status: 'approved',
    priority: 'low',
    complexity: 'very_high',
    dependsOn: ['components', 'layer-mgmt'],
  },
  {
    id: 'design-tokens',
    name: 'Design Tokens',
    description: 'Colors, typography',
    status: 'approved',
    priority: 'medium',
    complexity: 'medium',
    dependsOn: ['components'],
  },
  {
    id: 'plugins',
    name: 'Plugin System',
    description: 'Third-party plugin API',
    status: 'deferred',
    priority: 'deferred',
    complexity: 'very_high',
    dependsOn: ['canvas-engine', 'components'],
  },
];

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/FeatureMap',
  component: FeatureMap,

  decorators: [
    (Story: () => any) => (
      <div class="w-full p-4 bg-surface-page" style={{ 'min-height': '600px' }}>
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'fullscreen',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
  },

  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof FeatureMap>;

type Story = StoryObj<typeof FeatureMap>;

// =============================================================================
// Stories
// =============================================================================

/** Early research: 16 features all proposed, no priorities set yet. */
export const EarlyResearch: Story = {
  args: {
    features: earlyResearch,
    onPriorityChange: (id, p) => console.log('Priority:', id, p),
    onFeatureClick: id => console.log('Click:', id),
  },
};

/** After user prioritization: features have priorities and milestone assignments. */
export const Prioritized: Story = {
  args: {
    features: prioritized,
    onPriorityChange: (id, p) => console.log('Priority:', id, p),
    onFeatureClick: id => console.log('Click:', id),
  },
};

/** Implementation in progress: 5 completed, 3 in progress, rest planned. */
export const InProgress: Story = {
  args: {
    features: inProgress,
    onPriorityChange: (id, p) => console.log('Priority:', id, p),
    onFeatureClick: id => console.log('Click:', id),
  },
};

/** Interactive: clicking priority changes it. */
export const Interactive: Story = {
  render: () => {
    const [features, setFeatures] = createSignal(prioritized);
    const [lastAction, setLastAction] = createSignal('');

    return (
      <div>
        <FeatureMap
          features={features()}
          onPriorityChange={(id, priority) => {
            setFeatures(prev => prev.map(f => (f.id === id ? { ...f, priority } : f)));
            setLastAction(`Priority: ${id} → ${priority}`);
          }}
          onFeatureClick={id => setLastAction(`Clicked: ${id}`)}
          onClose={() => setLastAction('Close')}
        />
        <div class="mt-3 p-2 bg-surface-overlay rounded text-[10px] font-mono text-muted">
          Action: <span class="text-cyan-400">{lastAction() || '—'}</span>
        </div>
      </div>
    );
  },
};

/** Empty state: no features yet (research just started). */
export const Empty: Story = {
  args: {
    features: [],
  },
};
