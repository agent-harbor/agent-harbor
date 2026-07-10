/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CodeBlock Component Tests
 *
 * Tests for the reusable code block component covering:
 * - Basic rendering
 * - Language display
 * - Copy functionality
 * - Line numbers
 * - Collapsible behavior
 * - Accessibility
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent } from '@solidjs/testing-library';
import { Suspense } from 'solid-js';
import { CodeBlock, type CodeBlockProps } from '../CodeBlock';

vi.mock('@agent-harbor/webui-shared/lib/syntax-highlighter.js', () => ({
  highlightCode: vi.fn(() => new Promise<string>(() => {})),
}));

// =============================================================================
// Test Fixtures
// =============================================================================

const sampleCode = `function hello() {
  console.log("Hello, world!");
  return true;
}`;

const longCode = Array.from({ length: 20 }, (_, i) => `// Line ${i + 1}`).join('\n');

/**
 * Renders the CodeBlock with default props merged with overrides.
 */
function renderCodeBlock(props: Partial<CodeBlockProps> = {}) {
  const defaultProps: CodeBlockProps = {
    code: sampleCode,
    ...props,
  };

  return render(() => <CodeBlock {...defaultProps} />);
}

// =============================================================================
// Tests
// =============================================================================

describe('CodeBlock Component', () => {
  // Mock clipboard API
  beforeEach(() => {
    Object.assign(navigator, {
      clipboard: {
        writeText: vi.fn().mockResolvedValue(undefined),
      },
    });
  });

  // ---------------------------------------------------------------------------
  // Basic Rendering
  // ---------------------------------------------------------------------------
  describe('Basic Rendering', () => {
    it('test_renders_code_content: renders the code content', () => {
      renderCodeBlock({ code: 'const x = 1;' });

      expect(screen.getByText('const x = 1;')).toBeInTheDocument();
    });

    it('test_renders_code_block_container: renders with correct test id', () => {
      renderCodeBlock();

      expect(screen.getByTestId('code-block')).toBeInTheDocument();
    });

    it('test_renders_plain_code_without_suspending_for_pending_highlight', () => {
      const { container } = render(() => (
        <Suspense fallback={<div data-testid="outer-suspense">Suspended</div>}>
          <CodeBlock code="const x = 1;" language="typescript" />
        </Suspense>
      ));

      expect(screen.queryByTestId('outer-suspense')).toBeNull();
      expect(container.textContent).toContain('const x = 1;');
    });

    it('test_renders_header_by_default: renders header section', () => {
      renderCodeBlock();

      expect(screen.getByTestId('code-block-header')).toBeInTheDocument();
    });

    it('test_hides_header_when_disabled: hides header when showHeader is false', () => {
      renderCodeBlock({ showHeader: false });

      expect(screen.queryByTestId('code-block-header')).not.toBeInTheDocument();
    });
  });

  // ---------------------------------------------------------------------------
  // Language Display
  // ---------------------------------------------------------------------------
  describe('Language Display', () => {
    it('test_displays_language: shows language in header', () => {
      renderCodeBlock({ language: 'typescript' });

      expect(screen.getByTestId('code-block-language')).toHaveTextContent('TypeScript');
    });

    it('test_displays_title_over_language: shows title if provided', () => {
      renderCodeBlock({ language: 'typescript', title: 'Custom Title' });

      expect(screen.getByTestId('code-block-language')).toHaveTextContent('Custom Title');
    });

    it('test_displays_code_for_unknown: shows "code" for unknown language', () => {
      renderCodeBlock({});

      expect(screen.getByTestId('code-block-language')).toHaveTextContent('code');
    });

    it('test_handles_language_aliases: handles language aliases', () => {
      renderCodeBlock({ language: 'ts' });
      expect(screen.getByTestId('code-block-language')).toHaveTextContent('TypeScript');
    });

    it('test_handles_python_alias: handles py alias', () => {
      renderCodeBlock({ language: 'py' });
      expect(screen.getByTestId('code-block-language')).toHaveTextContent('Python');
    });
  });

  // ---------------------------------------------------------------------------
  // Copy Functionality
  // ---------------------------------------------------------------------------
  describe('Copy Functionality', () => {
    it('test_renders_copy_button: renders copy button in header', () => {
      renderCodeBlock();

      expect(screen.getByTestId('code-block-copy-button')).toBeInTheDocument();
    });

    it('test_copy_button_label: shows correct initial label', () => {
      renderCodeBlock();

      expect(screen.getByTestId('code-block-copy-button')).toHaveTextContent('Copy');
    });

    it('test_copy_button_copies_code: copies code to clipboard on click', async () => {
      renderCodeBlock({ code: 'test code' });

      const copyButton = screen.getByTestId('code-block-copy-button');
      await fireEvent.click(copyButton);

      expect(navigator.clipboard.writeText).toHaveBeenCalledWith('test code');
    });

    it('test_copy_button_shows_feedback: shows "Copied" after click', async () => {
      renderCodeBlock();

      const copyButton = screen.getByTestId('code-block-copy-button');
      await fireEvent.click(copyButton);

      expect(copyButton).toHaveTextContent('Copied');
    });

    it('test_copy_callback: calls onCopy callback', async () => {
      const onCopy = vi.fn();
      renderCodeBlock({ code: 'test code', onCopy });

      const copyButton = screen.getByTestId('code-block-copy-button');
      await fireEvent.click(copyButton);

      expect(onCopy).toHaveBeenCalledWith('test code');
    });

    it('test_copy_button_aria_label: has correct aria-label', () => {
      renderCodeBlock();

      const copyButton = screen.getByTestId('code-block-copy-button');
      expect(copyButton).toHaveAttribute('aria-label', 'Copy code');
    });
  });

  // ---------------------------------------------------------------------------
  // Line Numbers
  // ---------------------------------------------------------------------------
  describe('Line Numbers', () => {
    it('test_no_line_numbers_by_default: does not show line numbers by default', () => {
      renderCodeBlock();

      expect(screen.queryByTestId('code-line-0')).not.toBeInTheDocument();
    });

    it('test_shows_line_numbers_when_enabled: shows line numbers when enabled', () => {
      renderCodeBlock({ showLineNumbers: true });

      expect(screen.getByTestId('code-line-0')).toBeInTheDocument();
    });

    it('test_correct_line_count: shows correct number of lines', () => {
      const threeLineCode = 'line1\nline2\nline3';
      renderCodeBlock({ code: threeLineCode, showLineNumbers: true });

      expect(screen.getByTestId('code-line-0')).toBeInTheDocument();
      expect(screen.getByTestId('code-line-1')).toBeInTheDocument();
      expect(screen.getByTestId('code-line-2')).toBeInTheDocument();
      expect(screen.queryByTestId('code-line-3')).not.toBeInTheDocument();
    });
  });

  // ---------------------------------------------------------------------------
  // Collapsible Behavior
  // ---------------------------------------------------------------------------
  describe('Collapsible Behavior', () => {
    it('test_not_collapsible_by_default: not collapsible by default', () => {
      renderCodeBlock({ code: longCode });

      expect(screen.queryByTestId('code-block-expand-button')).not.toBeInTheDocument();
    });

    it('test_shows_expand_button_when_collapsible: shows expand button when collapsible', () => {
      renderCodeBlock({ code: longCode, collapsible: true });

      expect(screen.getByTestId('code-block-expand-button')).toBeInTheDocument();
    });

    it('test_no_expand_for_short_code: no expand button for short code', () => {
      renderCodeBlock({ code: 'short', collapsible: true });

      expect(screen.queryByTestId('code-block-expand-button')).not.toBeInTheDocument();
    });

    it('test_toggles_expansion: toggles expansion on click', async () => {
      renderCodeBlock({
        code: longCode,
        collapsible: true,
        collapsedLines: 5,
        initiallyExpanded: false,
      });

      const expandButton = screen.getByTestId('code-block-expand-button');

      // Initially shows "Show more"
      expect(expandButton).toHaveTextContent('Show');

      // Click to expand
      await fireEvent.click(expandButton);

      // Now shows "Collapse"
      expect(expandButton).toHaveTextContent('Collapse');
    });
  });

  // ---------------------------------------------------------------------------
  // Accessibility
  // ---------------------------------------------------------------------------
  describe('Accessibility', () => {
    it('test_copy_button_has_title: copy button has title attribute', () => {
      renderCodeBlock();

      const copyButton = screen.getByTestId('code-block-copy-button');
      expect(copyButton).toHaveAttribute('title', 'Copy code');
    });

    it('test_code_in_pre_element: code is in pre element for formatting', () => {
      renderCodeBlock();

      const preElement = screen.getByTestId('code-block-content').querySelector('pre');
      expect(preElement).toBeInTheDocument();
    });
  });

  // ---------------------------------------------------------------------------
  // Custom Styling
  // ---------------------------------------------------------------------------
  describe('Custom Styling', () => {
    it('test_custom_class: applies custom class', () => {
      renderCodeBlock({ class: 'custom-class' });

      const container = screen.getByTestId('code-block');
      expect(container).toHaveClass('custom-class');
    });

    it('test_max_height: applies max height style', () => {
      renderCodeBlock({ maxHeight: '200px' });

      const content = screen.getByTestId('code-block-content');
      expect(content).toHaveStyle({ maxHeight: '200px' });
    });
  });
});
