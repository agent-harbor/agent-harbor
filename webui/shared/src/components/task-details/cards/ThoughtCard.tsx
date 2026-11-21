/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ThoughtCard -- Card for THOUGHT events with markdown rendering.
 *
 * This component renders agent thinking/reasoning content with support for:
 * - Markdown content with bullet points (- converted to bullet)
 * - Code blocks with language header and copy button (via shared CodeBlock)
 * - Headers rendered with appropriate sizes
 *
 * **M0.6 Implementation**: Specialized card for thought/reasoning events.
 * **M19 Enhancement**: Uses shared CodeBlock component for consistent styling.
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
import { LinkifiedText, type OpenFileLinkHandler } from '../LinkifiedText.js';
import type { LinkSpan } from '../../../lib/hit-test.js';
import { hasActivityLinks } from '../../../lib/linkify.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the ThoughtCard component.
 */
export interface ThoughtCardProps {
  /** The row's index in the feed: every other row gets a faint tint (ActivityCard). */
  index?: number | undefined;
  /** The thought text content (may contain markdown) */
  thought: string;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
  /** Sender name for the activity card header */
  senderName?: string;
  /** The sender's tooltip: the full model id behind a model's name. */
  senderTitle?: string | undefined;
  /**
   * Click-to-open link spans resolved for this thought text (activity spans,
   * char ranges into `thought`). When present, the thought renders as
   * linkified plain text so the char offsets line up with the rendered text.
   */
  linkSpans?: LinkSpan[];
  /** Invoked when a file link in the thought is opened. */
  onOpenFileLink?: OpenFileLinkHandler;
  /**
   * The text is the agent's message, not its reasoning: an agent row headed
   * by the sender (the model's name), without the "thinking" label.
   */
  message?: boolean;
}

/**
 * Parsed content block from markdown.
 */
interface ContentBlock {
  type: 'text' | 'code' | 'header' | 'list' | 'listItem';
  content: string;
  language?: string;
  level?: number;
  /** For a list: its items, each with its own marker and depth. */
  items?: ListItem[];
}

/**
 * One item of a list: `1.` items keep their number and `-` items their
 * bullet, and an indented item nests under the one before it, so a numbered
 * summary with sub-bullets reads as the agent wrote it.
 */
interface ListItem {
  text: string;
  /** The number of an ordered item (`3.`), absent for a bullet. */
  number?: string;
  depth: number;
}

const LIST_ITEM = /^(\s*)([-*+]|\d{1,3}[.)])\s+(.*)$/;

// =============================================================================
// Markdown Parser
// =============================================================================

/**
 * Simple markdown parser for thought content.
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
  let currentListItems: ListItem[] = [];

  const flushListItems = () => {
    if (currentListItems.length > 0) {
      blocks.push({
        type: 'list',
        content: currentListItems.map(item => item.text).join('\n'),
        items: currentListItems,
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

    // A list item: `- a`, `* a`, `1. a`, indented to nest.
    const listMatch = line.match(LIST_ITEM);
    if (listMatch && (listMatch[3] ?? '').trim()) {
      const marker = listMatch[2] ?? '-';
      const item: ListItem = {
        text: (listMatch[3] ?? '').trim(),
        depth: Math.min(3, Math.floor((listMatch[1] ?? '').replace(/\t/g, '  ').length / 2)),
      };
      if (/^\d/.test(marker)) item.number = marker;
      currentListItems.push(item);
      i++;
      continue;
    }
    // An indented line after an item continues it.
    if (currentListItems.length > 0 && /^\s{2,}\S/.test(line)) {
      const last = currentListItems[currentListItems.length - 1]!;
      last.text = `${last.text} ${line.trim()}`;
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
        if (LIST_ITEM.test(nextLine)) break;

        textLines.push(nextTrimmed);
        i++;
      }

      // The agent's line breaks are kept: a summary's lines are its structure.
      blocks.push({
        type: 'text',
        content: textLines.join('\n'),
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
function BulletList(props: { items: ListItem[] }): JSX.Element {
  return (
    <ul class="space-y-1 pl-4" data-testid="bullet-list">
      <For each={props.items}>
        {item => (
          <li
            class="flex items-start gap-2 text-sm text-primary"
            style={{ 'margin-left': `${item.depth * 1.25}rem` }}
            data-depth={item.depth}
          >
            <span
              class={
                item.number
                  ? 'min-w-[1.25rem] flex-none text-right tabular-nums text-muted'
                  : 'mt-1 flex-none text-cyan-400'
              }
              aria-hidden="true"
            >
              {item.number ?? '•'}
            </span>
            <span class="min-w-0">{item.text}</span>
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
 * ThoughtCard component for rendering agent thinking/reasoning.
 *
 * Features:
 * - Markdown content with bullet points (- -> bullet)
 * - Code blocks with language header and copy button
 * - Headers rendered with appropriate sizes
 * - Dimmed styling for forked events
 */
export function ThoughtCard(props: ThoughtCardProps): JSX.Element {
  // Parse the markdown content
  const blocks = () => parseMarkdown(props.thought);

  // When the executor resolved click-to-open links for this thought, render the
  // raw text as linkified plain text (bypassing markdown) so the span char
  // offsets index into exactly the text that is displayed.
  const linkified = () => {
    const spans = props.linkSpans ?? [];
    return spans.length > 0 && hasActivityLinks(props.thought, spans);
  };

  // Handle copy
  const handleCopy = () => {
    void navigator.clipboard.writeText(props.thought);
  };

  return (
    <ActivityCard
      index={props.index}
      type="thought"
      title={props.message ? 'Message' : 'Thinking...'}
      senderName={props.senderName}
      senderTitle={props.senderTitle}
      actionLabel={props.message ? undefined : 'thinking'}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
    >
      <div class="space-y-3" data-testid="thought-content">
        <Show when={linkified()}>
          <p
            class="text-sm text-primary leading-relaxed whitespace-pre-wrap"
            data-testid="text-block"
          >
            <LinkifiedText
              text={props.thought}
              spans={props.linkSpans ?? []}
              {...(props.onOpenFileLink ? { onOpenFileLink: props.onOpenFileLink } : {})}
            />
          </p>
        </Show>
        <Show when={!linkified()}>
          <For each={blocks()}>
            {block => {
              switch (block.type) {
                case 'code':
                  return <CodeBlock code={block.content} language={block.language} />;

                case 'header':
                  return <Header content={block.content} level={block.level ?? 2} />;

                case 'list':
                  return <BulletList items={block.items ?? []} />;

                case 'text':
                default:
                  return (
                    <p
                      class="text-sm text-primary leading-relaxed whitespace-pre-line"
                      data-testid="text-block"
                    >
                      {block.content}
                    </p>
                  );
              }
            }}
          </For>

          {/* Empty state */}
          <Show when={blocks().length === 0}>
            <p class="text-sm text-muted italic">No content</p>
          </Show>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default ThoughtCard;
