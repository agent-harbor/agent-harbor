/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CodeBlock -- Reusable code block component with syntax highlighting and copy.
 *
 * This component provides a styled code block with:
 * - Language label in header
 * - Click-to-copy button in header (right side)
 * - Proper syntax highlighting colors
 * - Click feedback on copy
 * - Line numbers (optional)
 * - Expandable/collapsible for long content
 *
 * **M19 Implementation**: Shared code block component for consistent styling
 * across ThoughtCard, RanCard, and other components.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-gray-950)
 * - Background Tertiary: #111827 (bg-gray-900)
 * - Typography: JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createEffect, createSignal, Show, For, type JSX } from 'solid-js';
import { highlightCode } from '../../../lib/syntax-highlighter.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the CodeBlock component.
 */
export interface CodeBlockProps {
  /** The code content to display */
  code: string;
  /** Programming language for syntax highlighting hint */
  language?: string | undefined;
  /** Whether to show line numbers */
  showLineNumbers?: boolean;
  /** Maximum height before scrolling (CSS value, e.g., '200px' or '20rem') */
  maxHeight?: string;
  /** Whether the code block is initially expanded */
  initiallyExpanded?: boolean;
  /** Whether the code block can be expanded/collapsed */
  collapsible?: boolean;
  /** Number of lines to show when collapsed */
  collapsedLines?: number;
  /** Custom class name for the container */
  class?: string;
  /** Callback when code is copied */
  onCopy?: (code: string) => void;
  /** Title to display instead of language */
  title?: string;
  /** Whether to show the header at all */
  showHeader?: boolean;
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Gets a display name for a language.
 *
 * @param language - The language identifier
 * @returns Human-readable language name
 */
function getLanguageDisplayName(language: string | undefined): string {
  if (!language) {
    return 'code';
  }

  const displayNames: Record<string, string> = {
    ts: 'TypeScript',
    typescript: 'TypeScript',
    js: 'JavaScript',
    javascript: 'JavaScript',
    tsx: 'TypeScript (JSX)',
    jsx: 'JavaScript (JSX)',
    py: 'Python',
    python: 'Python',
    rs: 'Rust',
    rust: 'Rust',
    go: 'Go',
    rb: 'Ruby',
    ruby: 'Ruby',
    java: 'Java',
    cpp: 'C++',
    c: 'C',
    cs: 'C#',
    csharp: 'C#',
    sh: 'Shell',
    bash: 'Bash',
    zsh: 'Zsh',
    sql: 'SQL',
    json: 'JSON',
    yaml: 'YAML',
    yml: 'YAML',
    xml: 'XML',
    html: 'HTML',
    css: 'CSS',
    scss: 'SCSS',
    less: 'LESS',
    md: 'Markdown',
    markdown: 'Markdown',
    toml: 'TOML',
    ini: 'INI',
    dockerfile: 'Dockerfile',
    makefile: 'Makefile',
    plaintext: 'Text',
    text: 'Text',
  };

  return displayNames[language.toLowerCase()] || language;
}

/**
 * Splits code into lines for line number display.
 *
 * @param code - The code string
 * @returns Array of code lines
 */
function splitIntoLines(code: string): string[] {
  return code.split('\n');
}

// =============================================================================
// Component
// =============================================================================

/**
 * CodeBlock component for displaying code with syntax highlighting and copy.
 *
 * Features:
 * - Language label in header
 * - Click-to-copy button in header (right side)
 * - Visual feedback on copy (checkmark, "Copied!" text)
 * - Optional line numbers
 * - Optional collapsible behavior for long code
 * - Consistent styling with design guidelines
 */
export function CodeBlock(props: CodeBlockProps): JSX.Element {
  const [isCopied, setIsCopied] = createSignal(false);
  const [isExpanded, setIsExpanded] = createSignal(props.initiallyExpanded ?? true);

  const [highlighted, setHighlighted] = createSignal<string | null>(null);
  let highlightRequestSeq = 0;

  // Async syntax highlighting via Shiki. This is progressive enhancement:
  // plain code must render immediately and never suspend a parent route.
  createEffect(() => {
    const code = props.code;
    const lang = props.language;
    const requestSeq = ++highlightRequestSeq;
    setHighlighted(null);

    if (!lang || lang === 'text' || lang === 'plaintext') {
      return;
    }

    void highlightCode(code, lang)
      .then(html => {
        if (requestSeq === highlightRequestSeq) {
          setHighlighted(html);
        }
      })
      .catch(() => {
        if (requestSeq === highlightRequestSeq) {
          setHighlighted(null);
        }
      });
  });

  // Default to showing header
  const showHeader = () => props.showHeader !== false;

  // Calculate if content should be collapsible
  const lines = () => splitIntoLines(props.code);
  const collapsedLineCount = () => props.collapsedLines ?? 10;
  const isCollapsible = () => props.collapsible === true && lines().length > collapsedLineCount();

  // Get visible lines based on expanded state
  const visibleLines = () => {
    if (!isCollapsible() || isExpanded()) {
      return lines();
    }
    return lines().slice(0, collapsedLineCount());
  };

  // Handle copy action
  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(props.code);
      setIsCopied(true);

      if (props.onCopy) {
        props.onCopy(props.code);
      }

      // Reset after 1.5 seconds
      setTimeout(() => setIsCopied(false), 1500);
    } catch (err) {
      console.error('Failed to copy code:', err);
    }
  };

  // Handle expand/collapse
  const toggleExpanded = () => {
    setIsExpanded(!isExpanded());
  };

  // Get header text (title or language)
  const headerText = () => props.title || getLanguageDisplayName(props.language);

  return (
    <div
      class={`rounded-md overflow-hidden bg-surface-card border border-bdr ${props.class ?? ''}`}
      data-testid="code-block"
    >
      {/* Code header with language/title and copy button */}
      <Show when={showHeader()}>
        <div
          class={`
            flex items-center justify-between
            px-3 py-1.5
            bg-surface-overlay border-b border-bdr
          `}
          data-testid="code-block-header"
        >
          {/* Language/title label */}
          <span class="text-xs text-muted font-mono" data-testid="code-block-language">
            {headerText()}
          </span>

          {/* Copy button */}
          <button
            onClick={handleCopy}
            class={`
              flex items-center gap-1
              px-2 py-0.5 rounded
              text-xs
              transition-colors duration-200
              hover:bg-surface-hover
              ${isCopied() ? 'text-status-success' : 'text-muted hover:text-primary'}
            `}
            title={isCopied() ? 'Copied!' : 'Copy code'}
            aria-label={isCopied() ? 'Code copied' : 'Copy code'}
            data-testid="code-block-copy-button"
          >
            <Show
              when={!isCopied()}
              fallback={
                <>
                  {/* Checkmark icon */}
                  <svg
                    class="w-3 h-3"
                    fill="none"
                    stroke="currentColor"
                    viewBox="0 0 24 24"
                    aria-hidden="true"
                  >
                    <path
                      stroke-linecap="round"
                      stroke-linejoin="round"
                      stroke-width="2"
                      d="M5 13l4 4L19 7"
                    />
                  </svg>
                  <span>Copied</span>
                </>
              }
            >
              {/* Copy icon */}
              <svg
                class="w-3 h-3"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"
                />
              </svg>
              <span>Copy</span>
            </Show>
          </button>
        </div>
      </Show>

      {/* Code content */}
      <div
        class="overflow-x-auto"
        style={props.maxHeight ? { 'max-height': props.maxHeight } : undefined}
        data-testid="code-block-content"
      >
        <Show
          when={!props.showLineNumbers && highlighted()}
          fallback={
            <pre class="p-3 m-0">
              <Show
                when={props.showLineNumbers}
                fallback={
                  <code class="text-sm font-mono text-primary whitespace-pre">
                    {isCollapsible() && !isExpanded() ? visibleLines().join('\n') : props.code}
                  </code>
                }
              >
                {/* Code with line numbers */}
                <code class="text-sm font-mono text-primary whitespace-pre">
                  <For each={visibleLines()}>
                    {(line, index) => (
                      <div class="flex" data-testid={`code-line-${index()}`}>
                        <span
                          class={`
                            select-none
                            w-8 pr-3
                            text-right text-muted
                            border-r border-bdr mr-3
                          `}
                          aria-hidden="true"
                        >
                          {index() + 1}
                        </span>
                        <span>{line}</span>
                      </div>
                    )}
                  </For>
                </code>
              </Show>
            </pre>
          }
        >
          {/* Shiki-highlighted code (includes its own <pre><code> wrapper) */}
          <div
            class="p-3 text-sm font-mono [&>pre]:m-0 [&>pre]:bg-transparent"
            innerHTML={highlighted()!}
          />
        </Show>
      </div>

      {/* Expand/collapse button for long code */}
      <Show when={isCollapsible()}>
        <div class="border-t border-bdr">
          <button
            onClick={toggleExpanded}
            class={`
              w-full
              px-3 py-1.5
              text-xs text-muted
              hover:text-primary hover:bg-surface-overlay/50
              transition-colors duration-200
              flex items-center justify-center gap-1
            `}
            data-testid="code-block-expand-button"
          >
            <svg
              class={`w-3 h-3 transition-transform duration-200 ${isExpanded() ? 'rotate-180' : ''}`}
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M19 9l-7 7-7-7"
              />
            </svg>
            <span>
              {isExpanded()
                ? 'Collapse'
                : `Show ${lines().length - collapsedLineCount()} more lines`}
            </span>
          </button>
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default CodeBlock;
