/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ThoughtCard -- Card for THOUGHT events with markdown rendering.
 *
 * This component renders agent thinking/reasoning content with support for:
 * - Markdown content with bullet points (- converted to bullet)
 * - Code blocks with language header and copy button
 * - Headers rendered with appropriate sizes
 *
 * **M0.6 Implementation**: Specialized card for thought/reasoning events.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-gray-950)
 * - Background Tertiary: #111827 (bg-gray-900)
 * - Surface: #1f2937 (bg-gray-850)
 * - Text Primary: #ffffff
 * - Text Secondary: #d1d5db (gray-300)
 * - Typography: Manrope for UI, JetBrains Mono for code
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the ThoughtCard component.
 */
export interface ThoughtCardProps {
  /** The thought text content (may contain markdown) */
  thought: string;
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
 * Code block component with language header and copy button.
 */
function CodeBlock(props: { code: string; language?: string }): JSX.Element {
  const [isCopied, setIsCopied] = createSignal(false);

  const handleCopy = () => {
    void navigator.clipboard.writeText(props.code);
    setIsCopied(true);
    setTimeout(() => setIsCopied(false), 1500);
  };

  return (
    <div
      class="rounded-md overflow-hidden bg-gray-950 border border-gray-800"
      data-testid="code-block"
    >
      {/* Code header with language and copy button */}
      <div class="flex items-center justify-between px-3 py-1.5 bg-gray-900/50 border-b border-gray-800">
        <span class="text-xs text-gray-500 font-mono">
          {props.language || 'code'}
        </span>
        <button
          onClick={handleCopy}
          class={`
            flex items-center gap-1
            px-2 py-0.5 rounded
            text-xs text-gray-500
            hover:text-gray-300 hover:bg-gray-800
            transition-colors duration-200
          `}
          title={isCopied() ? 'Copied!' : 'Copy code'}
          aria-label={isCopied() ? 'Code copied' : 'Copy code'}
          data-testid="code-copy-button"
        >
          <Show
            when={!isCopied()}
            fallback={
              <>
                <svg class="w-3 h-3 text-green-400" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M5 13l4 4L19 7" />
                </svg>
                <span class="text-green-400">Copied</span>
              </>
            }
          >
            <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z" />
            </svg>
            <span>Copy</span>
          </Show>
        </button>
      </div>

      {/* Code content */}
      <pre class="p-3 overflow-x-auto">
        <code class="text-sm font-mono text-gray-300 whitespace-pre">
          {props.code}
        </code>
      </pre>
    </div>
  );
}

/**
 * Bullet list component.
 */
function BulletList(props: { content: string }): JSX.Element {
  const items = props.content.split('\n');

  return (
    <ul class="space-y-1 pl-4" data-testid="bullet-list">
      <For each={items}>
        {(item) => (
          <li class="flex items-start gap-2 text-sm text-gray-300">
            <span class="text-cyan-400 mt-1" aria-hidden="true">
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
      class={`text-white ${sizeClass}`}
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

  // Handle copy
  const handleCopy = () => {
    void navigator.clipboard.writeText(props.thought);
  };

  return (
    <ActivityCard
      type="thought"
      title="Thinking..."
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
    >
      <div class="space-y-3" data-testid="thought-content">
        <For each={blocks()}>
          {(block) => {
            switch (block.type) {
              case 'code': {
                const lang = block.language;
                return lang !== undefined
                  ? <CodeBlock code={block.content} language={lang} />
                  : <CodeBlock code={block.content} />;
              }

              case 'header':
                return <Header content={block.content} level={block.level ?? 2} />;

              case 'list':
                return <BulletList content={block.content} />;

              case 'text':
              default:
                return (
                  <p
                    class="text-sm text-gray-300 leading-relaxed"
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
          <p class="text-sm text-gray-500 italic">No content</p>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default ThoughtCard;
