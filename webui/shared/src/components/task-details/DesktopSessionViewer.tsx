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
 * **Design**: semantic tokens only (specs/Design-System/WebUI/center-views.md
 * VIEW-40..44): the section and inset surfaces, the status text tones, the
 * brand colour for the screenshot's outlines.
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
// Status tones (View layer responsibility)
// =============================================================================

/**
 * The status as a dot and a word in the semantic status tokens (VIEW-40):
 * the word in its AA text tone, the dot in the state's colour. Static: no
 * infinite animation on the page (TDP-AREQ15).
 */
const STATUS_TONE: Record<string, { text: string; dot: string }> = {
  success: { text: 'text-status-success-text', dot: 'bg-status-success' },
  warning: { text: 'text-status-waiting-text', dot: 'bg-status-waiting' },
  muted: { text: 'text-secondary', dot: 'bg-status-skipped' },
};
const statusTone = (semanticColor: string) => STATUS_TONE[semanticColor] ?? STATUS_TONE['muted']!;

/** The roles the screenshot outlines. */
const OUTLINED_ROLES = ['button', 'text-field', 'link', 'checkbox', 'radio', 'menu-item'];

// =============================================================================
// Sub-components
// =============================================================================

function TreeNode(props: { node: AccessibilityNode; depth: number }): JSX.Element {
  const [expanded, setExpanded] = createSignal(props.depth < 2);
  const hasChildren = () => props.node.children && props.node.children.length > 0;
  const iconName = () => getNodeRoleIcon(props.node.role);

  return (
    <div
      data-testid={`tree-node-${props.node.id}`}
      role="treeitem"
      aria-expanded={hasChildren() ? expanded() : undefined}
    >
      <button
        type="button"
        onClick={() => hasChildren() && setExpanded(!expanded())}
        class={`
          flex min-h-6 w-full items-center gap-1.5 rounded px-2 py-0.5 text-left text-xs transition-colors
          hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60
          ${hasChildren() ? 'cursor-pointer' : 'cursor-default'}
        `}
        style={{ 'padding-left': `${props.depth * 16 + 8}px` }}
        disabled={!hasChildren()}
      >
        {/* Expand/collapse chevron */}
        <Show when={hasChildren()} fallback={<span class="w-3 flex-shrink-0" />}>
          <svg
            class={`h-3 w-3 flex-shrink-0 text-secondary transition-transform duration-150 ${expanded() ? 'rotate-90' : ''}`}
            fill="none"
            stroke="currentColor"
            viewBox="0 0 24 24"
            aria-hidden="true"
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M9 5l7 7-7 7"
            />
          </svg>
        </Show>

        {/* Role */}
        <span class="flex-shrink-0 font-mono text-secondary" data-icon={iconName()}>
          {props.node.role}
        </span>

        {/* Name */}
        <span class="truncate text-primary" title={props.node.name}>
          {truncateNodeName(props.node.name, 30)}
        </span>

        {/* Value */}
        <Show when={props.node.value}>
          <span class="truncate text-secondary">= {props.node.value}</span>
        </Show>

        {/* Bounds */}
        <span class="ml-auto flex-shrink-0 font-mono text-[11px] tabular-nums text-muted">
          {formatBounds(props.node.bounds)}
        </span>
      </button>

      {/* Children */}
      <Show when={expanded() && hasChildren()}>
        <div role="group">
          <For each={props.node.children}>
            {child => <TreeNode node={child} depth={props.depth + 1} />}
          </For>
        </div>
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
 * - Top: one header row with the status, the focused app and the platform
 *
 * Narrower than two 240 px panels, the tree wraps under the screenshot.
 */
export function DesktopSessionViewer(props: DesktopSessionViewerProps): JSX.Element {
  const tone = () => statusTone(getSessionStatusColor(props.session.status));
  // The screenshot's own pixels: the outlines are placed in its coordinates,
  // so they stay on their elements however the image is scaled.
  const [natural, setNatural] = createSignal<{ width: number; height: number }>();

  return (
    <div class="w-full text-[13px]" data-testid="desktop-session-viewer">
      {/* Header: one row (VIEW-40) */}
      <div class="mb-2 flex min-h-8 flex-wrap items-center gap-x-3 gap-y-1 px-1">
        <span class="text-sm font-medium text-heading">Desktop session</span>
        <span class="flex items-center gap-1.5" data-testid="session-status">
          <span class={`h-2 w-2 rounded-full ${tone().dot}`} aria-hidden="true" />
          <span class={`text-xs font-medium capitalize ${tone().text}`}>
            {props.session.status}
          </span>
        </span>
        <Show when={props.session.currentApp}>
          <span class="min-w-0 truncate text-xs text-secondary">
            Focused: <span class="text-primary">{props.session.currentApp}</span>
          </span>
        </Show>
        <span class="chip chip-neutral ml-auto" data-testid="platform-label">
          {props.session.platform}
        </span>
      </div>

      {/* Split view */}
      <div class="flex flex-wrap gap-3" data-testid="split-view">
        {/* Left: Screenshot */}
        <div class="min-w-[240px] flex-1">
          <Show
            when={props.session.screenshotUrl}
            fallback={
              <div
                class="flex h-48 flex-col items-center justify-center gap-1 rounded-lg border border-bdr bg-surface-inset text-xs text-secondary"
                data-testid="no-screenshot"
              >
                <span class="font-medium text-primary">No screenshot available</span>
                <span>The session has not captured the screen yet.</span>
              </div>
            }
          >
            {/* Letterboxed on the inset surface, never upscaled past 1:1 (VIEW-41). */}
            <div class="flex justify-center overflow-hidden rounded-lg border border-bdr bg-surface-inset">
              <div class="relative">
                <img
                  src={props.session.screenshotUrl}
                  alt={`Desktop session screenshot - ${props.session.currentApp || 'desktop'}`}
                  class="block h-auto max-w-full"
                  data-testid="session-screenshot"
                  onLoad={event =>
                    setNatural({
                      width: event.currentTarget.naturalWidth,
                      height: event.currentTarget.naturalHeight,
                    })
                  }
                />
                {/* Bounding boxes for interactive elements: a 2 px brand outline
                    with a 1 px contrasting halo, legible on any screenshot. */}
                <Present when={props.accessibilityTree ? natural() : undefined}>
                  {size => {
                    const interactiveNodes = () =>
                      flattenTree(props.accessibilityTree!)
                        .filter(f => OUTLINED_ROLES.includes(f.node.role))
                        .slice(0, 20); // Limit overlays for performance
                    const pct = (value: number, of: number) => `${(value / of) * 100}%`;
                    return (
                      <For each={interactiveNodes()}>
                        {flatNode => (
                          <div
                            class="pointer-events-none absolute rounded-sm border-2 border-brand-primary"
                            style={{
                              left: pct(flatNode.node.bounds.x, size().width),
                              top: pct(flatNode.node.bounds.y, size().height),
                              width: pct(flatNode.node.bounds.width, size().width),
                              height: pct(flatNode.node.bounds.height, size().height),
                              'box-shadow':
                                '0 0 0 1px var(--surface-page), inset 0 0 0 1px var(--surface-page)',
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
            </div>
          </Show>
        </div>

        {/* Right: Accessibility tree */}
        <div class="max-h-[400px] min-w-[240px] flex-1 overflow-y-auto rounded-lg border border-bdr bg-surface-inset">
          <div class="sticky top-0 border-b border-bdr bg-surface-inset px-3 py-2">
            <span class="text-xs font-medium text-secondary">Accessibility tree</span>
          </div>
          <Present
            when={props.accessibilityTree}
            fallback={
              <div class="p-4 text-center text-xs text-secondary">
                {props.loading ? 'Loading the tree…' : 'No accessibility tree available'}
              </div>
            }
          >
            {tree => (
              <div
                class="py-1"
                role="tree"
                aria-label="Accessibility tree"
                data-testid="accessibility-tree"
              >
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
