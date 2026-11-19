/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskCompletedCard -- Card for TASK COMPLETED events with markdown summary.
 *
 * This component renders task completion summaries with support for:
 * - Markdown content with bullet points (- converted to bullet)
 * - Code blocks with language header and copy button (via shared CodeBlock)
 * - Headers rendered with appropriate sizes
 *
 * **M0.6 Implementation**: Specialized card for task completion events.
 * **PRD Reference**: Agent-Activity-TUI-PRD.md - TASK COMPLETED card type.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-surface-page)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Surface: #1f2937 (bg-gray-850)
 * - Text Primary: #ffffff
 * - Text Secondary: #d1d5db (gray-300)
 * - Typography: Manrope for UI, JetBrains Mono for code
 */

import { For, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard.js';
import { CodeBlock } from '../../common/CodeBlock/index.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the TaskCompletedCard component.
 */
export interface TaskCompletedCardProps {
  /** The row's index in the feed: every other row gets a faint tint (ActivityCard). */
  index?: number | undefined;
  /** The summary text content (may contain markdown) */
  summary: string;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
}

/**
 * Parsed content block from markdown.
 */
interface ContentBlock {
  type: 'text' | 'code' | 'header' | 'list' | 'listItem';
  content: string;
  language?: string;
  level?: number;
}

// =============================================================================
// Markdown Parser
// =============================================================================

/**
 * Simple markdown parser for summary content.
 *
 * Supports:
 * - Headers (# ## ###)
 * - Code blocks (```language ... ```)
 * - Bullet lists (- or *)
 * - Regular text paragraphs
 *
 * @param text - The markdown text to parse
 * @returns Array of content blocks
 */
function parseMarkdown(text: string): ContentBlock[] {
  const blocks: ContentBlock[] = [];
  const lines = text.split('\n');

  let i = 0;
  let currentListItems: string[] = [];

  const flushListItems = () => {
    if (currentListItems.length > 0) {
      blocks.push({
        type: 'list',
        content: currentListItems.join('\n'),
      });
      currentListItems = [];
    }
  };

  while (i < lines.length) {
    const line = lines[i] ?? '';

    // Check for code block
    if (line.startsWith('```')) {
      flushListItems();

      const languagePart = line.slice(3).trim();
      const language = languagePart || undefined;
      const codeLines: string[] = [];
      i++;

      while (i < lines.length) {
        const currentLine = lines[i];
        if (currentLine !== undefined && currentLine.startsWith('```')) {
          break;
        }
        codeLines.push(currentLine ?? '');
        i++;
      }

      const codeBlock: ContentBlock = {
        type: 'code',
        content: codeLines.join('\n'),
      };
      if (language !== undefined) {
        codeBlock.language = language;
      }
      blocks.push(codeBlock);

      i++; // Skip closing ```
      continue;
    }

    // Check for header
    const headerMatch = line.match(/^(#{1,6})\s+(.+)$/);
    if (headerMatch) {
      flushListItems();

      const content = headerMatch[2] ?? '';
      const level = (headerMatch[1] ?? '').length;

      blocks.push({
        type: 'header',
        content,
        level,
      });

      i++;
      continue;
    }

    // Check for list item (- or *)
    const listMatch = line.match(/^[-*]\s+(.+)$/);
    if (listMatch) {
      currentListItems.push(listMatch[1] ?? '');
      i++;
      continue;
    }

    // Regular text
    const trimmedLine = line.trim();
    if (trimmedLine) {
      flushListItems();

      // Combine consecutive text lines into a paragraph
      const textLines: string[] = [trimmedLine];
      i++;

      while (i < lines.length) {
        const nextLine = lines[i];
        if (nextLine === undefined) break;
        const nextTrimmed = nextLine.trim();
        if (!nextTrimmed) break;
        if (nextLine.startsWith('```')) break;
        if (nextLine.match(/^#{1,6}\s/)) break;
        if (nextLine.match(/^[-*]\s/)) break;

        textLines.push(nextTrimmed);
        i++;
      }

      blocks.push({
        type: 'text',
        content: textLines.join(' '),
      });
    } else {
      // Empty line - just skip
      i++;
    }
  }

  flushListItems();

  return blocks;
}

// =============================================================================
// Sub-components
// =============================================================================

/**
 * Bullet list component.
 */
function BulletList(props: { content: string }): JSX.Element {
  const items = props.content.split('\n');

  return (
    <ul class="space-y-1 pl-4" data-testid="bullet-list">
      <For each={items}>
        {item => (
          <li class="flex items-start gap-2 text-sm text-primary">
            <span class="text-emerald-400 mt-1" aria-hidden="true">
              •
            </span>
            <span>{item}</span>
          </li>
        )}
      </For>
    </ul>
  );
}

/**
 * Header component with appropriate sizing.
 */
function Header(props: { content: string; level: number }): JSX.Element {
  const sizeClasses = [
    '', // 0 - not used
    'text-xl font-bold', // h1
    'text-lg font-semibold', // h2
    'text-base font-semibold', // h3
    'text-sm font-semibold', // h4
    'text-sm font-medium', // h5
    'text-xs font-medium uppercase tracking-wide', // h6
  ];

  const sizeClass = sizeClasses[props.level] || sizeClasses[3];

  return (
    <div
      class={`text-heading ${sizeClass}`}
      role="heading"
      aria-level={props.level}
      data-testid={`header-${props.level}`}
    >
      {props.content}
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * TaskCompletedCard component for rendering task completion summaries.
 *
 * Features:
 * - "TASK COMPLETED" title with success styling
 * - Markdown content with bullet points
 * - Code blocks with language header and copy button
 * - Headers rendered with appropriate sizes
 * - Dimmed styling for forked events
 */
export function TaskCompletedCard(props: TaskCompletedCardProps): JSX.Element {
  // Parse the markdown content
  const blocks = () => parseMarkdown(props.summary);

  // Handle copy
  const handleCopy = () => {
    void navigator.clipboard.writeText(props.summary);
  };

  return (
    <ActivityCard
      index={props.index}
      type="completed"
      title="Task Completed"
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
    >
      <div class="space-y-3" data-testid="task-completed-content">
        <For each={blocks()}>
          {block => {
            switch (block.type) {
              case 'code':
                return <CodeBlock code={block.content} language={block.language} />;

              case 'header':
                return <Header content={block.content} level={block.level ?? 2} />;

              case 'list':
                return <BulletList content={block.content} />;

              case 'text':
              default:
                return (
                  <p class="text-sm text-primary leading-relaxed" data-testid="text-block">
                    {block.content}
                  </p>
                );
            }
          }}
        </For>

        {/* Empty state */}
        <Show when={blocks().length === 0}>
          <p class="text-sm text-muted italic">No summary provided</p>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default TaskCompletedCard;
