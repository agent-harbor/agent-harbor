/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for TaskCompletedCard.
 *
 * These stories render TaskCompletedCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the task completion card.
 *
 * States covered:
 * - Simple completion summary
 * - Markdown with bullet points
 * - Code blocks with language highlighting
 * - Mixed content (text, code, lists, headers)
 * - Long summary with detailed content
 * - Dimmed state (forked timeline)
 * - Empty state
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { TaskCompletedCard } from './TaskCompletedCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/Cards/TaskCompletedCard',
  component: TaskCompletedCard,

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
} satisfies Meta<typeof TaskCompletedCard>;

type Story = StoryObj<typeof TaskCompletedCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Simple completion summary.
 * Basic text content without any markdown formatting.
 */
export const SimpleSummary: Story = {
  args: {
    summary:
      'I have successfully completed the task. The authentication module has been updated with proper error handling and all tests are passing.',
    timestamp: '14:24',
  },
};

/**
 * Summary with bullet points.
 * Markdown list items rendered with emerald bullets.
 */
export const WithBulletPoints: Story = {
  args: {
    summary: `I have fixed the issue. Here's what was done:

- Updated the user permissions module
- Fixed the API endpoint validation
- Added proper error handling for edge cases
- Increased test coverage to 95%`,
    timestamp: '14:25',
  },
};

/**
 * Summary with code block.
 * Shows code that was implemented or fixed.
 */
export const WithCodeBlock: Story = {
  args: {
    summary: `The bug has been fixed. The issue was in the data parsing logic:

\`\`\`typescript
// Fixed implementation
function parseUserData(input: unknown): UserData {
  if (!isValidInput(input)) {
    throw new ValidationError('Invalid input format');
  }
  return {
    id: input.id,
    name: input.name.trim(),
    email: input.email.toLowerCase(),
  };
}
\`\`\`

The function now properly validates input before processing.`,
    timestamp: '14:26',
  },
};

/**
 * Summary with multiple code blocks.
 * Different languages showing before/after or related changes.
 */
export const MultipleCodeBlocks: Story = {
  args: {
    summary: `Refactoring complete. Here are the key changes:

\`\`\`rust
// Updated Rust backend
impl UserService {
    pub async fn authenticate(&self, credentials: Credentials) -> Result<Token> {
        let user = self.find_user(&credentials.email).await?;
        self.verify_password(&user, &credentials.password)?;
        self.generate_token(&user)
    }
}
\`\`\`

And the corresponding TypeScript client:

\`\`\`typescript
// Updated client integration
async function login(email: string, password: string): Promise<AuthResult> {
  const response = await api.post('/auth/login', { email, password });
  return response.data;
}
\`\`\`

Both sides now properly handle authentication errors.`,
    timestamp: '14:27',
  },
};

/**
 * Summary with headers and sections.
 * Organized completion report with clear sections.
 */
export const WithHeaders: Story = {
  args: {
    summary: `## Task Summary

Successfully implemented the requested feature.

### Changes Made

Updated the core module with new functionality.

### Testing

All unit tests and integration tests pass.

### Notes

The implementation follows the existing code patterns and is fully backward compatible.`,
    timestamp: '14:28',
  },
};

/**
 * Mixed content summary.
 * Combines text, headers, lists, and code blocks.
 */
export const MixedContent: Story = {
  args: {
    summary: `## Implementation Complete

I have successfully completed the feature request.

### What was done

- Created new API endpoints for user management
- Implemented proper input validation
- Added comprehensive error handling
- Updated documentation

### Key Code Changes

\`\`\`typescript
class UserController {
  async createUser(req: Request, res: Response) {
    const validated = await this.validate(req.body);
    const user = await this.userService.create(validated);
    return res.status(201).json(user);
  }
}
\`\`\`

### Next Steps

The feature is ready for review and testing in the staging environment.`,
    timestamp: '14:29',
  },
};

/**
 * Long detailed summary.
 * Extended content demonstrating scrolling behavior.
 */
export const LongContent: Story = {
  args: {
    summary: `## Comprehensive Implementation Report

I have completed the requested task with the following deliverables.

### Architecture Changes

The system has been refactored to follow clean architecture principles:
- Separated concerns between presentation and business logic
- Implemented repository pattern for data access
- Added service layer for business rules
- Created proper DTOs for API responses

### Database Updates

\`\`\`sql
-- New indexes for performance
CREATE INDEX idx_users_email ON users(email);
CREATE INDEX idx_sessions_user_id ON sessions(user_id);
CREATE INDEX idx_audit_log_timestamp ON audit_log(created_at);
\`\`\`

### API Endpoints

The following new endpoints were added:
- \`POST /api/v2/users\` - Create user with validation
- \`PUT /api/v2/users/:id\` - Update user profile
- \`DELETE /api/v2/users/:id\` - Soft delete user
- \`GET /api/v2/users/:id/activity\` - Get user activity log

### Security Improvements

- Implemented rate limiting on authentication endpoints
- Added CSRF protection to all state-changing operations
- Updated password hashing to use Argon2id
- Added audit logging for sensitive operations

### Performance Optimizations

\`\`\`typescript
// Implemented connection pooling
const pool = createPool({
  min: 2,
  max: 10,
  idleTimeoutMs: 30000,
  acquireTimeoutMs: 5000,
});
\`\`\`

### Test Coverage

- Unit tests: 94% coverage
- Integration tests: 87% coverage
- E2E tests: All critical paths covered

### Documentation

Updated the following documentation:
- API reference with OpenAPI spec
- Development setup guide
- Deployment procedures
- Troubleshooting guide

The implementation is complete and ready for review.`,
    timestamp: '14:30',
  },
};

/**
 * Dimmed task completed card.
 * Reduced opacity for events after fork point.
 */
export const Dimmed: Story = {
  args: {
    summary:
      'This task was completed before the fork point and is now dimmed to indicate it belongs to the previous timeline branch.',
    timestamp: '10:00',
    isDimmed: true,
  },
};

/**
 * Dimmed with complex content.
 * Shows dimmed styling with mixed content.
 */
export const DimmedWithContent: Story = {
  args: {
    summary: `## Previous Task Summary

This was the result of the previous attempt:

- Fixed the initial bug
- Updated tests
- Deployed to staging

\`\`\`bash
npm run build && npm run deploy:staging
\`\`\`

This branch has been forked from this point.`,
    timestamp: '09:45',
    isDimmed: true,
  },
};

/**
 * Empty summary state.
 * Shows placeholder when no content is provided.
 */
export const Empty: Story = {
  args: {
    summary: '',
    timestamp: '14:31',
  },
};

/**
 * Quick one-liner summary.
 * Minimal completion message.
 */
export const OneLiner: Story = {
  args: {
    summary: 'Done.',
    timestamp: '14:32',
  },
};

/**
 * Summary with error context.
 * Shows what was fixed and how.
 */
export const ErrorFix: Story = {
  args: {
    summary: `Fixed the TypeError that was occurring in production.

The issue was caused by accessing a property on an undefined object:

\`\`\`typescript
// Before (buggy)
const name = user.profile.name;

// After (fixed)
const name = user?.profile?.name ?? 'Unknown';
\`\`\`

Added proper null checks throughout the codebase to prevent similar issues.`,
    timestamp: '14:33',
  },
};
