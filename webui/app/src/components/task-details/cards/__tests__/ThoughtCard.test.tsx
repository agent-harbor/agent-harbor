/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.6: ThoughtCard Component Tests
 *
 * Comprehensive test suite for the ThoughtCard component covering:
 * - Markdown rendering (headers, lists, code blocks, text)
 * - Bullet point conversion
 * - Code block copy functionality
 * - Dimmed styling
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

import { ThoughtCard } from '../ThoughtCard';

describe('M0.6: ThoughtCard Component Tests', () => {
  afterEach(() => {
    cleanup();
  });

  describe('Basic Rendering', () => {
    it('renders thought content as text', () => {
      render(() => <ThoughtCard thought="This is a simple thought." timestamp="10:30:00" />);

      // Should render the thought card
      const card = screen.getByTestId('activity-card');
      expect(card).toBeTruthy();

      // Should render the content
      const content = screen.getByTestId('thought-content');
      expect(content).toBeTruthy();
      expect(content.textContent).toContain('This is a simple thought.');
    });

    it('shows empty state for empty thought', () => {
      render(() => <ThoughtCard thought="" timestamp="10:30:00" />);

      const content = screen.getByTestId('thought-content');
      expect(content.textContent).toContain('No content');
    });

    it('applies dimmed styling when isDimmed is true', () => {
      render(() => <ThoughtCard thought="Dimmed thought" timestamp="10:30:00" isDimmed={true} />);

      const card = screen.getByTestId('activity-card');
      expect(card.classList.contains('opacity-50')).toBe(true);
    });
  });

  describe('Markdown Headers', () => {
    it('renders h1 header with appropriate styling', () => {
      render(() => <ThoughtCard thought="# Main Header" timestamp="10:30:00" />);

      const header = screen.getByTestId('header-1');
      expect(header).toBeTruthy();
      expect(header.textContent).toBe('Main Header');
      expect(header.getAttribute('aria-level')).toBe('1');
    });

    it('renders h2 header', () => {
      render(() => <ThoughtCard thought="## Secondary Header" timestamp="10:30:00" />);

      const header = screen.getByTestId('header-2');
      expect(header).toBeTruthy();
      expect(header.textContent).toBe('Secondary Header');
    });

    it('renders h3 header', () => {
      render(() => <ThoughtCard thought="### Tertiary Header" timestamp="10:30:00" />);

      const header = screen.getByTestId('header-3');
      expect(header).toBeTruthy();
      expect(header.textContent).toBe('Tertiary Header');
    });

    it('renders multiple headers', () => {
      render(() => (
        <ThoughtCard
          thought={`# First Header
## Second Header
### Third Header`}
          timestamp="10:30:00"
        />
      ));

      expect(screen.getByTestId('header-1')).toBeTruthy();
      expect(screen.getByTestId('header-2')).toBeTruthy();
      expect(screen.getByTestId('header-3')).toBeTruthy();
    });
  });

  describe('Bullet Lists', () => {
    it('renders bullet list with dash syntax', () => {
      render(() => (
        <ThoughtCard
          thought={`- First item
- Second item
- Third item`}
          timestamp="10:30:00"
        />
      ));

      const list = screen.getByTestId('bullet-list');
      expect(list).toBeTruthy();

      // Should have bullet markers
      expect(list.textContent).toContain('First item');
      expect(list.textContent).toContain('Second item');
      expect(list.textContent).toContain('Third item');

      // Check for bullet characters (converted from -)
      const bullets = list.querySelectorAll('li');
      expect(bullets.length).toBe(3);
    });

    it('renders bullet list with asterisk syntax', () => {
      render(() => (
        <ThoughtCard
          thought={`* Item one
* Item two`}
          timestamp="10:30:00"
        />
      ));

      const list = screen.getByTestId('bullet-list');
      expect(list).toBeTruthy();
      expect(list.textContent).toContain('Item one');
      expect(list.textContent).toContain('Item two');
    });
  });

  describe('Code Blocks', () => {
    it('renders code block with language', () => {
      render(() => (
        <ThoughtCard
          thought={`\`\`\`typescript
const x = 1;
\`\`\``}
          timestamp="10:30:00"
        />
      ));

      const codeBlock = screen.getByTestId('code-block');
      expect(codeBlock).toBeTruthy();
      // CodeBlock component displays proper language name (TypeScript, not typescript)
      expect(codeBlock.textContent).toContain('TypeScript');
      expect(codeBlock.textContent).toContain('const x = 1');
    });

    it('renders code block without language', () => {
      render(() => (
        <ThoughtCard
          thought={`\`\`\`
plain code
\`\`\``}
          timestamp="10:30:00"
        />
      ));

      const codeBlock = screen.getByTestId('code-block');
      expect(codeBlock).toBeTruthy();
      expect(codeBlock.textContent).toContain('code');
      expect(codeBlock.textContent).toContain('plain code');
    });

    it('has copy button in code block', () => {
      render(() => (
        <ThoughtCard
          thought={`\`\`\`javascript
console.log('hello');
\`\`\``}
          timestamp="10:30:00"
        />
      ));

      // Uses shared CodeBlock component with data-testid="code-block-copy-button"
      const copyButton = screen.getByTestId('code-block-copy-button');
      expect(copyButton).toBeTruthy();
      expect(copyButton.textContent).toContain('Copy');
    });

    it('shows copied feedback when code copy button clicked', async () => {
      // Mock clipboard API
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.assign(navigator, {
        clipboard: { writeText },
      });

      render(() => (
        <ThoughtCard
          thought={`\`\`\`javascript
console.log('hello');
\`\`\``}
          timestamp="10:30:00"
        />
      ));

      // Uses shared CodeBlock component with data-testid="code-block-copy-button"
      const copyButton = screen.getByTestId('code-block-copy-button');
      await fireEvent.click(copyButton);

      expect(writeText).toHaveBeenCalledWith("console.log('hello');");
      expect(copyButton.textContent).toContain('Copied');
    });

    it('renders multiple code blocks', () => {
      render(() => (
        <ThoughtCard
          thought={`\`\`\`python
print("hello")
\`\`\`

Some text

\`\`\`bash
echo "world"
\`\`\``}
          timestamp="10:30:00"
        />
      ));

      const codeBlocks = screen.getAllByTestId('code-block');
      expect(codeBlocks.length).toBe(2);
    });
  });

  describe('Text Paragraphs', () => {
    it('renders plain text as paragraph', () => {
      render(() => <ThoughtCard thought="This is a plain text paragraph." timestamp="10:30:00" />);

      const textBlock = screen.getByTestId('text-block');
      expect(textBlock).toBeTruthy();
      expect(textBlock.textContent).toBe('This is a plain text paragraph.');
    });

    it('keeps consecutive text lines in one paragraph, with their line breaks', () => {
      render(() => (
        <ThoughtCard
          thought={`Line one
Line two
Line three`}
          timestamp="10:30:00"
        />
      ));

      const textBlock = screen.getByTestId('text-block');
      expect(textBlock).toBeTruthy();
      expect(textBlock.textContent).toBe('Line one\nLine two\nLine three');
      expect(textBlock.className).toContain('whitespace-pre-line');
    });

    it("keeps a numbered summary's items and their nested bullets (Codex's final message)", () => {
      render(() => (
        <ThoughtCard
          thought={`Here is a summary:

1. Read Cargo.toml — confirmed deps
2. Created src/validate.rs with three functions:
   - validate_email() — format check
   - validate_range() — range check
3. Ran clippy — no warnings

Files created:
- src/validate.rs (validation helpers)`}
          timestamp="10:30:00"
        />
      ));
      const lists = screen.getAllByTestId('bullet-list');
      expect(lists.length).toBe(2);
      const items = lists[0]!.querySelectorAll('li');
      expect(items.length).toBe(5);
      expect(items[0]!.textContent).toBe('1.Read Cargo.toml — confirmed deps');
      expect(items[2]!.getAttribute('data-depth')).toBe('1');
      expect(items[2]!.textContent).toBe('•validate_email() — format check');
      expect(items[4]!.textContent).toBe('3.Ran clippy — no warnings');
      expect(lists[1]!.querySelectorAll('li').length).toBe(1);
    });

    it('separates paragraphs by empty lines', () => {
      render(() => (
        <ThoughtCard
          thought={`First paragraph.

Second paragraph.`}
          timestamp="10:30:00"
        />
      ));

      const textBlocks = screen.getAllByTestId('text-block');
      expect(textBlocks.length).toBe(2);
    });
  });

  describe('Mixed Content', () => {
    it('renders mixed markdown content correctly', () => {
      render(() => (
        <ThoughtCard
          thought={`# Analysis

I need to consider the following:

- Check the input validation
- Review the error handling
- Test edge cases

Here's the relevant code:

\`\`\`typescript
function validate(input: string): boolean {
  return input.length > 0;
}
\`\`\`

## Next Steps

Continue with implementation.`}
          timestamp="10:30:00"
        />
      ));

      // Should have headers
      expect(screen.getByTestId('header-1')).toBeTruthy();
      expect(screen.getByTestId('header-2')).toBeTruthy();

      // Should have bullet list
      expect(screen.getByTestId('bullet-list')).toBeTruthy();

      // Should have code block
      expect(screen.getByTestId('code-block')).toBeTruthy();

      // Should have text paragraphs
      const textBlocks = screen.getAllByTestId('text-block');
      expect(textBlocks.length).toBeGreaterThan(0);
    });
  });

  describe('Card Copy Functionality', () => {
    it('copies entire thought content when card copy clicked', async () => {
      const writeText = vi.fn().mockResolvedValue(undefined);
      Object.assign(navigator, {
        clipboard: { writeText },
      });

      render(() => <ThoughtCard thought="Full thought content to copy" timestamp="10:30:00" />);

      // ThoughtCard passes onCopy to ActivityCard, which shows copy button
      const copyButton = screen.getByTestId('card-copy-button');
      await fireEvent.click(copyButton);

      expect(writeText).toHaveBeenCalledWith('Full thought content to copy');
    });
  });

  describe('Styling', () => {
    it('renders text with appropriate styling', () => {
      render(() => <ThoughtCard thought="Styled text" timestamp="10:30:00" />);

      const textBlock = screen.getByTestId('text-block');
      expect(textBlock.classList.contains('text-sm')).toBe(true);
      expect(textBlock.classList.contains('text-primary')).toBe(true);
    });

    it('renders code with monospace font', () => {
      render(() => (
        <ThoughtCard
          thought={`\`\`\`
code
\`\`\``}
          timestamp="10:30:00"
        />
      ));

      const codeBlock = screen.getByTestId('code-block');
      const codeElement = codeBlock.querySelector('code');
      expect(codeElement?.classList.contains('font-mono')).toBe(true);
    });

    it('renders bullet points with cyan accent', () => {
      render(() => <ThoughtCard thought={`- Item`} timestamp="10:30:00" />);

      const list = screen.getByTestId('bullet-list');
      const bullet = list.querySelector('span.text-cyan-400');
      expect(bullet).toBeTruthy();
    });
  });

  // ---------------------------------------------------------------------------
  // M3 Verification Tests - Card Types (Thought)
  // ---------------------------------------------------------------------------

  describe('M3 Verification Tests', () => {
    /**
     * M3 Verification: test_thought_card_markdown_bullet_points
     *
     * Verifies that thought cards render "- " markdown syntax as bullet points
     * using the bullet character "•" instead of the raw dash.
     *
     * This is a key UX requirement for readable agent reasoning display.
     */
    it('test_thought_card_markdown_bullet_points: renders dash syntax as bullet points', () => {
      render(() => (
        <ThoughtCard
          thought={`- First point
- Second point
- Third point`}
          timestamp="10:30:00"
        />
      ));

      // Should have a bullet list
      const list = screen.getByTestId('bullet-list');
      expect(list).toBeTruthy();

      // Should have bullet markers (• characters)
      const bullets = list.querySelectorAll('span.text-cyan-400');
      expect(bullets.length).toBe(3);

      // Each bullet should contain the • character
      bullets.forEach(bullet => {
        expect(bullet.textContent).toBe('•');
      });

      // List items should contain the original text (without the dash prefix)
      const listItems = list.querySelectorAll('li');
      expect(listItems.length).toBe(3);
      expect(listItems[0]?.textContent).toContain('First point');
      expect(listItems[1]?.textContent).toContain('Second point');
      expect(listItems[2]?.textContent).toContain('Third point');
    });

    /**
     * M3 Verification: test_thought_card_code_block_header
     *
     * Verifies that code blocks in thought cards have:
     * 1. A language header showing the detected/specified language
     * 2. A copy button for copying the code content
     *
     * Uses the shared CodeBlock component for consistent styling.
     */
    it('test_thought_card_code_block_header: renders code block with language header and copy button', () => {
      render(() => (
        <ThoughtCard
          thought={`\`\`\`typescript
const greeting = "Hello, World!";
console.log(greeting);
\`\`\``}
          timestamp="10:30:00"
        />
      ));

      // Should have a code block
      const codeBlock = screen.getByTestId('code-block');
      expect(codeBlock).toBeTruthy();

      // Should display the language name (TypeScript, not typescript)
      // The CodeBlock component capitalizes/formats language names
      expect(codeBlock.textContent).toContain('TypeScript');

      // Should have a copy button
      const copyButton = screen.getByTestId('code-block-copy-button');
      expect(copyButton).toBeTruthy();
      expect(copyButton.textContent).toContain('Copy');

      // Should contain the code content
      expect(codeBlock.textContent).toContain('const greeting');
      expect(codeBlock.textContent).toContain('Hello, World!');
    });
  });
});
