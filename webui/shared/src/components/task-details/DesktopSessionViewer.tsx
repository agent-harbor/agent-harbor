/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 11: Desktop Session Viewer Component
 *
 * Displays a desktop automation session with a split view: screenshot on the
 * left with highlighted bounding boxes, and a collapsible accessibility tree
 * on the right. Shows session status and platform information.
 *
 * **Architecture Pattern**: Pure view component following MVVM. All business
 * logic lives in the ViewModel (computer-use-vm.ts). The component only handles
 * rendering and user interaction.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Dark surface backgrounds
 * - Status colors: green (active), amber (paused), gray (completed)
 */

import { Present } from '../common/Present';
import { createSignal, For, Show, type JSX } from 'solid-js';
import {
  getNodeRoleIcon,
  formatBounds,
  flattenTree,
  getSessionStatusColor,
  truncateNodeName,
  type AccessibilityNode,
  type DesktopSessionStatus,
} from '../../viewmodel/computer-use-vm.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Desktop session data for the viewer.
 */
export interface DesktopSessionData {
  id: string;
  sessionId: string;
  platform: string;
  status: DesktopSessionStatus;
  screenshotUrl?: string;
  currentApp?: string;
  startedAt: string;
}

/**
 * Props for the DesktopSessionViewer component.
 */
export interface DesktopSessionViewerProps {
  /** Desktop session data */
  session: DesktopSessionData;
  /** Accessibility tree root node (if available) */
  accessibilityTree?: AccessibilityNode;
  /** Whether data is still loading */
  loading?: boolean;
}

// =============================================================================
// Color mapping helpers (View layer responsibility)
// =============================================================================

function statusColorClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'text-emerald-400';
    case 'warning':
      return 'text-amber-400';
    case 'muted':
      return 'text-muted';
    default:
      return 'text-secondary';
  }
}

function statusDotClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'bg-emerald-400';
    case 'warning':
      return 'bg-amber-400';
    case 'muted':
      return 'bg-gray-500';
    default:
      return 'bg-gray-500';
  }
}

// =============================================================================
// Sub-components
// =============================================================================

function TreeNode(props: { node: AccessibilityNode; depth: number }): JSX.Element {
  const [expanded, setExpanded] = createSignal(props.depth < 2);
  const hasChildren = () => props.node.children && props.node.children.length > 0;
  const iconName = () => getNodeRoleIcon(props.node.role);

  return (
    <div data-testid={`tree-node-${props.node.id}`}>
      <button
        onClick={() => hasChildren() && setExpanded(!expanded())}
        class={`
          w-full flex items-center gap-1.5 py-1 px-2 text-left text-xs
          hover:bg-white/[0.03] rounded transition-colors
          ${hasChildren() ? 'cursor-pointer' : 'cursor-default'}
        `}
        style={{ 'padding-left': `${props.depth * 16 + 8}px` }}
        disabled={!hasChildren()}
      >
        {/* Expand/collapse chevron */}
        <Show when={hasChildren()} fallback={<span class="w-3" />}>
          <svg
            class={`w-3 h-3 text-muted transition-transform duration-150 flex-shrink-0 ${expanded() ? 'rotate-90' : ''}`}
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M9 5l7 7-7 7"
            />
          </svg>
        </Show>

        {/* Role badge */}
        <span class="text-cyan-400/70 font-mono flex-shrink-0" data-icon={iconName()}>
          {props.node.role}
        </span>

        {/* Name */}
        <span class="text-primary truncate" title={props.node.name}>
          {truncateNodeName(props.node.name, 30)}
        </span>

        {/* Value */}
        <Show when={props.node.value}>
          <span class="text-muted truncate">= {props.node.value}</span>
        </Show>

        {/* Bounds */}
        <span class="text-muted/50 font-mono ml-auto flex-shrink-0 text-[10px]">
          {formatBounds(props.node.bounds)}
        </span>
      </button>

      {/* Children */}
      <Show when={expanded() && hasChildren()}>
        <For each={props.node.children}>
          {child => <TreeNode node={child} depth={props.depth + 1} />}
        </For>
      </Show>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * Desktop Session Viewer.
 *
 * Split view showing:
 * - Left: Screenshot with bounding box overlays for interactive elements
 * - Right: Collapsible accessibility tree
 * - Top: Session status indicator and platform label
 */
export function DesktopSessionViewer(props: DesktopSessionViewerProps): JSX.Element {
  const statusColor = () => getSessionStatusColor(props.session.status);

  return (
    <div class="w-full" data-testid="desktop-session-viewer">
      {/* Header */}
      <div class="flex items-center justify-between mb-3 px-1">
        <div class="flex items-center gap-2">
          <span class="text-sm font-medium text-primary">Desktop Session</span>
          {/* Status indicator */}
          <div class="flex items-center gap-1.5">
            <span
              class={`w-2 h-2 rounded-full ${statusDotClass(statusColor())} ${props.session.status === 'active' ? 'animate-pulse' : ''}`}
            />
            <span class={`text-xs capitalize ${statusColorClass(statusColor())}`}>
              {props.session.status}
            </span>
          </div>
        </div>
        {/* Platform label */}
        <span
          class="text-xs px-2 py-0.5 rounded-full bg-surface-hover border border-bdr text-secondary"
          data-testid="platform-label"
        >
          {props.session.platform}
        </span>
      </div>

      {/* Current app */}
      <Show when={props.session.currentApp}>
        <div class="text-xs text-muted mb-2 px-1">
          Focused: <span class="text-cyan-400/80">{props.session.currentApp}</span>
        </div>
      </Show>

      {/* Split view */}
      <div class="flex gap-3" data-testid="split-view">
        {/* Left: Screenshot */}
        <div class="flex-1 min-w-0">
          <Show
            when={props.session.screenshotUrl}
            fallback={
              <div
                class="flex items-center justify-center h-48 rounded-lg border border-bdr bg-surface-hover text-muted text-sm"
                data-testid="no-screenshot"
              >
                No screenshot available
              </div>
            }
          >
            <div class="relative rounded-lg overflow-hidden border border-bdr">
              <img
                src={props.session.screenshotUrl}
                alt={`Desktop session screenshot - ${props.session.currentApp || 'desktop'}`}
                class="w-full h-auto"
                data-testid="session-screenshot"
              />
              {/* Bounding box overlays for interactive elements */}
              <Present when={props.accessibilityTree}>
                {tree => {
                  const interactiveNodes = () =>
                    flattenTree(tree())
                      .filter(f =>
                        ['button', 'text-field', 'link', 'checkbox', 'radio', 'menu-item'].includes(
                          f.node.role,
                        ),
                      )
                      .slice(0, 20); // Limit overlays for performance

                  return (
                    <For each={interactiveNodes()}>
                      {flatNode => (
                        <div
                          class="absolute border border-cyan-400/40 bg-cyan-400/5 pointer-events-none"
                          style={{
                            left: `${flatNode.node.bounds.x}px`,
                            top: `${flatNode.node.bounds.y}px`,
                            width: `${flatNode.node.bounds.width}px`,
                            height: `${flatNode.node.bounds.height}px`,
                          }}
                          title={`${flatNode.node.role}: ${flatNode.node.name}`}
                          data-testid="bounding-box"
                        />
                      )}
                    </For>
                  );
                }}
              </Present>
            </div>
          </Show>
        </div>

        {/* Right: Accessibility tree */}
        <div class="flex-1 min-w-0 max-h-[400px] overflow-y-auto rounded-lg border border-bdr bg-surface-hover">
          <div class="p-2 border-b border-bdr/50">
            <span class="text-xs font-medium text-secondary">Accessibility Tree</span>
          </div>
          <Present
            when={props.accessibilityTree}
            fallback={
              <div class="p-4 text-center text-muted text-xs">
                {props.loading ? 'Loading tree...' : 'No accessibility tree available'}
              </div>
            }
          >
            {tree => (
              <div class="py-1" data-testid="accessibility-tree">
                <TreeNode node={tree()} depth={0} />
              </div>
            )}
          </Present>
        </div>
      </div>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default DesktopSessionViewer;
