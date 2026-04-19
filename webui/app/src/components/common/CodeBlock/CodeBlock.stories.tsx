/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for CodeBlock.
 *
 * These stories render CodeBlock directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises
 * a specific visual state of the code block component.
 *
 * States covered:
 * - Basic code display
 * - Different languages
 * - With line numbers
 * - Long code with collapse
 * - Copy functionality
 * - Without header
 * - Custom title
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { CodeBlock } from './CodeBlock';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Common/CodeBlock',
  component: CodeBlock,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-surface-page">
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
} satisfies Meta<typeof CodeBlock>;

type Story = StoryObj<typeof CodeBlock>;

// =============================================================================
// Sample Code Snippets
// =============================================================================

const typeScriptCode = `interface User {
  id: string;
  name: string;
  email: string;
}

async function fetchUser(id: string): Promise<User | null> {
  const response = await api.get(\`/users/\${id}\`);
  return response.data;
}`;

const pythonCode = `def fibonacci(n: int) -> int:
    """Calculate the nth Fibonacci number."""
    if n <= 1:
        return n
    return fibonacci(n - 1) + fibonacci(n - 2)

# Example usage
for i in range(10):
    print(f"F({i}) = {fibonacci(i)}")`;

const rustCode = `fn process_data(input: &str) -> Result<String, Error> {
    let parsed = parse_input(input)?;
    let processed = transform(parsed);

    Ok(format!("Processed: {}", processed))
}`;

const jsonCode = `{
  "name": "agent-harbor",
  "version": "1.0.0",
  "dependencies": {
    "solid-js": "^1.8.0",
    "tailwindcss": "^3.4.0"
  }
}`;

const longCode = Array.from(
  { length: 30 },
  (_, i) => `// Line ${i + 1}: This is a comment demonstrating long code`,
).join('\n');

// =============================================================================
// Stories
// =============================================================================

/**
 * Basic TypeScript code block.
 * Shows the default appearance with language label and copy button.
 */
export const TypeScript: Story = {
  args: {
    code: typeScriptCode,
    language: 'typescript',
  },
};

/**
 * Python code block.
 * Demonstrates language detection for Python.
 */
export const Python: Story = {
  args: {
    code: pythonCode,
    language: 'python',
  },
};

/**
 * Rust code block.
 * Shows Rust syntax with proper language label.
 */
export const Rust: Story = {
  args: {
    code: rustCode,
    language: 'rust',
  },
};

/**
 * JSON code block.
 * Displays formatted JSON with proper styling.
 */
export const JSON: Story = {
  args: {
    code: jsonCode,
    language: 'json',
  },
};

/**
 * Code with line numbers.
 * Shows line numbers on the left side.
 */
export const WithLineNumbers: Story = {
  args: {
    code: typeScriptCode,
    language: 'typescript',
    showLineNumbers: true,
  },
};

/**
 * Long code with collapse.
 * Demonstrates collapsible behavior for long code blocks.
 */
export const LongCodeCollapsible: Story = {
  args: {
    code: longCode,
    language: 'typescript',
    collapsible: true,
    collapsedLines: 10,
    initiallyExpanded: false,
  },
};

/**
 * Long code expanded.
 * Shows the expanded state of a collapsible code block.
 */
export const LongCodeExpanded: Story = {
  args: {
    code: longCode,
    language: 'typescript',
    collapsible: true,
    collapsedLines: 10,
    initiallyExpanded: true,
  },
};

/**
 * Without header.
 * Code block without the language/copy header.
 */
export const NoHeader: Story = {
  args: {
    code: typeScriptCode,
    language: 'typescript',
    showHeader: false,
  },
};

/**
 * Custom title.
 * Uses a custom title instead of the language name.
 */
export const CustomTitle: Story = {
  args: {
    code: typeScriptCode,
    language: 'typescript',
    title: 'user-service.ts',
  },
};

/**
 * With max height.
 * Demonstrates scrolling behavior with max height constraint.
 */
export const WithMaxHeight: Story = {
  args: {
    code: longCode,
    language: 'typescript',
    maxHeight: '200px',
  },
};

/**
 * Unknown language.
 * Shows fallback for unrecognized languages.
 */
export const UnknownLanguage: Story = {
  args: {
    code: 'print("Hello")',
    language: 'brainfuck',
  },
};

/**
 * No language specified.
 * Shows default "code" label when no language is provided.
 */
export const NoLanguage: Story = {
  args: {
    code: 'Some code snippet',
  },
};

/**
 * Shell command.
 * Demonstrates shell/bash code display.
 */
export const Shell: Story = {
  args: {
    code: `#!/bin/bash
cd /project
npm install
npm run build
echo "Build complete!"`,
    language: 'bash',
  },
};

/**
 * With line numbers and collapse.
 * Combines line numbers with collapsible behavior.
 */
export const LineNumbersAndCollapsible: Story = {
  args: {
    code: longCode,
    language: 'typescript',
    showLineNumbers: true,
    collapsible: true,
    collapsedLines: 10,
    initiallyExpanded: false,
  },
};
