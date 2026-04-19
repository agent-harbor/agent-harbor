/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ThoughtCard.
 *
 * These stories render ThoughtCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the thought/reasoning card.
 *
 * States covered:
 * - Simple text thought
 * - Markdown with bullet points
 * - Code blocks with language highlighting
 * - Headers at various levels
 * - Mixed content (text, code, lists, headers)
 * - Dimmed state
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { ThoughtCard } from './ThoughtCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/Cards/ThoughtCard',
  component: ThoughtCard,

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
} satisfies Meta<typeof ThoughtCard>;

type Story = StoryObj<typeof ThoughtCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Simple text thought.
 * Basic text content without any markdown formatting.
 */
export const SimpleText: Story = {
  args: {
    thought:
      'I need to analyze the codebase structure to understand how the components are organized. The file tree suggests a typical React/SolidJS project with components organized by feature.',
    timestamp: '10:23:15',
  },
};

/**
 * Thought with bullet points.
 * Markdown list items rendered with cyan bullets.
 */
export const WithBulletPoints: Story = {
  args: {
    thought: `I've identified several areas that need attention:

- The authentication module lacks proper error handling
- Database queries are not optimized for large datasets
- Test coverage is below 80% in the core modules
- Some API endpoints don't validate input properly`,
    timestamp: '10:24:30',
  },
};

/**
 * Thought with code block.
 * Syntax highlighted code with language header and copy button.
 */
export const WithCodeBlock: Story = {
  args: {
    thought: `The function signature should be updated to include proper typing:

\`\`\`typescript
interface UserData {
  id: string;
  name: string;
  email: string;
  createdAt: Date;
}

async function fetchUser(id: string): Promise<UserData | null> {
  const response = await api.get(\`/users/\${id}\`);
  return response.data;
}
\`\`\`

This ensures type safety throughout the codebase.`,
    timestamp: '10:25:45',
  },
};

/**
 * Thought with multiple code blocks.
 * Different languages with appropriate highlighting.
 */
export const MultipleCodeBlocks: Story = {
  args: {
    thought: `Here's how to implement the same pattern in different languages:

\`\`\`rust
fn process_data(input: &str) -> Result<String, Error> {
    let parsed = parse_input(input)?;
    Ok(format!("Processed: {}", parsed))
}
\`\`\`

And the equivalent in TypeScript:

\`\`\`typescript
function processData(input: string): string {
  const parsed = parseInput(input);
  return \`Processed: \${parsed}\`;
}
\`\`\`

Both follow the same pattern but with language-specific idioms.`,
    timestamp: '10:26:30',
  },
};

/**
 * Thought with headers.
 * Different header levels rendered with appropriate sizes.
 */
export const WithHeaders: Story = {
  args: {
    thought: `## Analysis Summary

The codebase follows clean architecture principles with clear separation of concerns.

### Strengths

The component structure is well-organized and follows best practices.

### Areas for Improvement

Some modules could benefit from better documentation and test coverage.

#### Specific Recommendations

Consider implementing a consistent error handling strategy across all modules.`,
    timestamp: '10:27:15',
  },
};

/**
 * Mixed content thought.
 * Combines text, headers, lists, and code blocks.
 */
export const MixedContent: Story = {
  args: {
    thought: `## Implementation Plan

I'll need to make the following changes:

- Update the data model to support new fields
- Modify the API endpoints
- Add proper validation

### Code Changes

The main modification in the service layer:

\`\`\`typescript
class UserService {
  async updateUser(id: string, data: Partial<UserData>): Promise<User> {
    const validated = this.validate(data);
    return this.repository.update(id, validated);
  }
}
\`\`\`

This approach ensures data integrity while maintaining backward compatibility.`,
    timestamp: '10:28:00',
  },
};

/**
 * Long thought with detailed analysis.
 * Extended content demonstrating scrolling behavior.
 */
export const LongContent: Story = {
  args: {
    thought: `## Comprehensive Code Review

After analyzing the entire repository, I've identified several patterns and areas that need attention.

### Architecture Overview

The application follows a layered architecture with:
- Presentation layer (components)
- Business logic layer (services)
- Data access layer (repositories)
- Infrastructure layer (external APIs)

### Key Findings

- The component library is well-structured with proper separation of concerns
- State management uses a combination of local state and context providers
- API calls are centralized in service modules
- Error boundaries are implemented at strategic points

### Performance Considerations

The following areas could benefit from optimization:

\`\`\`typescript
// Current implementation - re-renders on every change
const DataTable = () => {
  const [data, setData] = useState([]);
  return data.map(item => <Row key={item.id} data={item} />);
};

// Optimized version with memoization
const DataTable = memo(() => {
  const [data, setData] = useState([]);
  return data.map(item => <MemoizedRow key={item.id} data={item} />);
});
\`\`\`

### Recommendations

- Implement lazy loading for large data sets
- Add proper caching strategies
- Consider using virtual scrolling for long lists
- Add performance monitoring

### Next Steps

I'll proceed with implementing the recommended changes in order of priority.`,
    timestamp: '10:29:30',
  },
};

/**
 * Dimmed thought card.
 * Reduced opacity for events after fork point.
 */
export const Dimmed: Story = {
  args: {
    thought:
      'This thought was recorded before the fork point and is now dimmed to indicate it belongs to the previous timeline branch.',
    timestamp: '10:00:00',
    isDimmed: true,
  },
};

/**
 * Empty thought state.
 * Shows placeholder when no content is provided.
 */
export const Empty: Story = {
  args: {
    thought: '',
    timestamp: '10:30:00',
  },
};
