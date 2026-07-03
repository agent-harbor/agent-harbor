/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Start-Up Agent prompt template with LLM API cache optimization.
 *
 * The prompt is structured for maximum cache efficiency:
 * 1. STATIC SECTION (cached across all sessions):
 *    - Strategy documentation
 *    - Reference loop driver TypeScript code
 *    - Output format specification
 *
 * 2. REPOSITORY CONTEXT (cached per repository):
 *    - Repository structure and patterns
 *    - Existing status files (if any)
 *    - Languages and frameworks detected
 *
 * 3. TASK-SPECIFIC SECTION (not cached):
 *    - User's task prompt
 *
 * This maximizes cache hits when running multiple tasks in the same repo.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md - Execution strategies section
 * @see specs/Public/Long-Horizon-Loop-Driver.status.org - M14 milestone
 */

import type { Strategy } from '../types.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Repository context for the Start-Up Agent prompt.
 */
export interface RepositoryContext {
  /** Brief summary of repository structure */
  structure: string;
  /** Programming languages detected */
  languages: string[];
  /** Frameworks and tools detected */
  frameworks: string[];
  /** Existing status files (paths) */
  statusFiles: string[];
  /** Existing spec files summary (if any) */
  existingSpecs?: string | undefined;
  /** Key patterns observed (e.g., monorepo, microservices) */
  patterns?: string[] | undefined;
}

/**
 * Options for building the startup prompt.
 */
export interface StartupPromptOptions {
  /** User's task prompt */
  taskPrompt: string;
  /** Repository context (optional, for cache optimization) */
  repoContext?: RepositoryContext | undefined;
  /** Reference loop driver code to include (optional) */
  loopDriverCode?: string | undefined;
}

// =============================================================================
// Strategy Documentation (Static Section)
// =============================================================================

/**
 * Static documentation about execution strategies.
 *
 * This content is identical across all Start-Up Agent sessions,
 * allowing LLM API prefix caching to be maximally effective.
 */
const STRATEGY_DOCUMENTATION = `
# Execution Strategies

Your role is to analyze the user's task and determine the best execution strategy.
Select ONE of the following strategies based on your analysis:

## 1. ONE_OFF
**Simple, well-defined tasks that can be completed in a single session.**

Characteristics:
- Single file or small, localized change
- Clear, unambiguous requirements
- No planning document needed
- Direct implementation with optional review pass
- Estimated completion: < 1 hour

Example tasks:
- "Add a logout button to the navbar"
- "Fix the typo in README.md"
- "Update the version number in package.json"
- "Add a simple utility function"
- "Fix a specific bug with known location"

Select ONE_OFF when:
- The task scope is narrow and well-defined
- Requirements are unambiguous
- No architectural decisions needed
- Change is isolated to 1-3 files

## 2. PLANNING
**Complex tasks requiring structured development with milestones.**

Characteristics:
- Creates a status.org file with milestones, deliverables, verification criteria
- Full loop execution (implementation -> coordinator -> reviews -> supervisor)
- Multiple iterations until all milestones complete
- Progress tracked via status file updates
- Estimated completion: hours to days

Example tasks:
- "Implement user authentication with JWT and social login"
- "Add a real-time notification system"
- "Refactor the database layer to support multiple backends"
- "Build a new admin dashboard"
- "Add comprehensive test coverage for module X"

Select PLANNING when:
- Task spans multiple files or systems
- Multiple distinct milestones are identifiable
- Task requires coordination between components
- Verification criteria are testable
- Existing specifications or requirements exist

## 3. RESEARCH
**Novel tasks requiring domain research before planning.**

Characteristics:
- Research session conducts web search first
- Synthesizes findings into a research report
- Transitions to PLANNING with research context injected
- Useful for unfamiliar technologies or complex integrations
- Estimated completion: hours to days (includes research time)

Example tasks:
- "Build a real-time collaboration feature like Google Docs"
- "Integrate with the new OpenAI Assistants API"
- "Add support for WebAuthn passwordless authentication"
- "Implement end-to-end encryption for messaging"
- "Add SAML SSO integration"

Select RESEARCH when:
- Task involves unfamiliar technologies or APIs
- Implementation approach is uncertain
- Best practices need to be discovered
- External documentation must be consulted
- Competitive analysis would be valuable

## 4. CUSTOM
**Tasks that benefit from specialized iteration patterns.**

Characteristics:
- Custom loop logic for task-specific patterns
- May have different stopping conditions
- Supports bounded (max iterations) or unbounded loops
- Useful for exploratory or repetitive tasks

Example custom loops:
- **Bug Hunt**: Iterate searching for bugs until none found
- **Security Audit**: Iterate checking for vulnerabilities systematically
- **Spec Validation**: Iterate checking spec compliance until all pass
- **Performance Tuning**: Iterate optimizing until benchmark targets met
- **Code Migration**: Iterate converting legacy patterns to modern equivalents

Select CUSTOM when:
- Task is exploratory (finding issues rather than fixing known ones)
- Task has natural iteration patterns
- Standard planning milestones don't fit
- Task requires systematic coverage of codebase

## 5. SPEC_WRITING
**New products or complex features requiring specification before implementation.**

Characteristics:
- Triggers automated specification writing process
- Performs market research and technical research
- Generates complete specification suite (PRD, Architecture, etc.)
- Runs specialized spec review agents
- Upon completion, transitions to PLANNING
- Estimated completion: days to weeks

Example tasks:
- "Build a credential management system for AI agents"
- "Design a new billing and subscription module"
- "Create a mobile app for managing agent tasks"
- "Build a marketplace for agent templates"
- "Design a multi-tenant architecture"

Select SPEC_WRITING when:
- Task describes a new product or major system
- No existing specification covers the functionality
- Significant architectural decisions are needed
- Multiple user types or complex workflows involved
- Task requires competitive analysis or market research

## Strategy Selection Matrix

| Criterion          | ONE_OFF           | PLANNING          | RESEARCH          | CUSTOM           | SPEC_WRITING      |
|--------------------|-------------------|-------------------|-------------------|------------------|-------------------|
| Task scope         | Single feature    | Multi-feature     | Unknown domain    | Exploratory      | New product       |
| Estimated time     | < 1 hour          | Hours to days     | Research + impl   | Variable         | Days to weeks     |
| Clear requirements | Yes               | Yes               | No                | Partially        | No (to be defined)|
| Existing specs     | N/A               | Cover the task    | Partial coverage  | Partial          | No coverage       |
| Output             | Code changes      | Code + status     | Research + code   | Variable         | Spec + code       |

# Manager SDK Tool Surface

When this startup or manager session is launched by REST, Agent Harbor API
access is limited to the task-scoped TaskOrchestrationSDK. The process receives
\`AH_SDK_TOKEN\` and \`AH_SDK_BASE_URL\`; use SDK capabilities only:

- discover capabilities
- spawn task-scoped sub-sessions
- subscribe to session events
- read task/session/milestone state
- read/write loop-state with ETag conflict handling
- append milestone entries
- read/write/append/search manager memory
- use task-scoped context-files and feedback APIs
- send outbound notifications with \`channels.notify\`

Do not create tasks or mutate infrastructure knobs such as agents, runtimes,
sandbox, fleet, executor hosts, user preferences, channel registrations, admin
state, credentials, or billing. Those decisions are made before manager launch.
`;

/**
 * JSON output format specification for the Start-Up Agent.
 */
const OUTPUT_FORMAT_SPECIFICATION = `
# Output Format

You MUST create a JSON file at /tmp/startup_decision.json with your analysis.

The JSON schema is:

\`\`\`json
{
  "strategy": "ONE_OFF | PLANNING | RESEARCH | CUSTOM | SPEC_WRITING",
  "reasoning": "Detailed explanation of why this strategy was selected",
  "planningHints": {
    "suggestedMilestones": ["M1: milestone description", "M2: ..."],
    "estimatedComplexity": "low | medium | high"
  },
  "researchQuestions": ["question1", "question2", ...],
  "customLoopConfig": {
    "loopType": "bug_hunt | security_audit | spec_validation | performance_tuning | custom",
    "maxIterations": 10,
    "targetPath": "optional path to focus on",
    "description": "description of the custom loop behavior"
  },
  "specWritingConfig": {
    "specType": "quick | deep",
    "productBrief": "brief description for spec writing"
  }
}
\`\`\`

Field requirements by strategy:

- **ONE_OFF**: Only \`strategy\` and \`reasoning\` are required.

- **PLANNING**: Include \`planningHints\` with suggested milestones.
  - \`suggestedMilestones\`: Array of milestone descriptions (3-7 items)
  - \`estimatedComplexity\`: Assessment of task complexity

- **RESEARCH**: Include \`researchQuestions\`.
  - \`researchQuestions\`: Array of specific questions to research (2-5 items)
  - \`planningHints\`: Optional, if you can anticipate the structure after research

- **CUSTOM**: Include \`customLoopConfig\`.
  - \`loopType\`: Type of custom loop
  - \`maxIterations\`: Maximum iterations (required for safety)
  - \`targetPath\`: Optional focus area
  - \`description\`: Human-readable description

- **SPEC_WRITING**: Include \`specWritingConfig\`.
  - \`specType\`: "quick" for features/subsystems, "deep" for new products
  - \`productBrief\`: Brief description for the spec writing process

# Critical Requirements

1. Always write the JSON file to /tmp/startup_decision.json
2. The \`reasoning\` field must explain your analysis process
3. For PLANNING, suggest concrete, testable milestones
4. For RESEARCH, ask specific, answerable questions
5. For CUSTOM, clearly describe the iteration pattern
6. For SPEC_WRITING, assess scope accurately (quick vs deep)
`;

/**
 * Reference loop driver code for CUSTOM strategy.
 *
 * This is included in the prompt so the agent can understand
 * how to customize loop behavior.
 */
const DEFAULT_LOOP_DRIVER_CODE = `
// Reference Loop Driver Implementation (TypeScript)
// Agents can reference this to understand loop customization options

interface CustomLoop {
  /** Maximum iterations before forced termination */
  maxIterations?: number;

  /** Determines if the loop should continue after an iteration */
  shouldContinue(iteration: number, result: IterationResult): Promise<boolean>;

  /** Optional: customize the prompt for each iteration */
  getPrompt?(iteration: number, context: LoopContext): Promise<string>;
}

interface IterationResult {
  /** Did the iteration find issues/bugs/violations? */
  issuesFound: number;
  /** Did the iteration fix/address any issues? */
  issuesFixed: number;
  /** Custom data from the iteration */
  data?: Record<string, unknown>;
}

interface LoopContext {
  /** Workspace path */
  workspace: string;
  /** Original task prompt */
  originalPrompt: string;
  /** Data from previous iterations */
  previousIterations: IterationResult[];
}

// Example: Bug Hunt Loop
const bugHuntLoop: CustomLoop = {
  maxIterations: 10,
  async shouldContinue(iteration, result) {
    // Continue while we're still finding and fixing bugs
    return result.issuesFound > 0 && result.issuesFixed > 0;
  },
  async getPrompt(iteration, context) {
    const previous = context.previousIterations;
    const totalFound = previous.reduce((sum, r) => sum + r.issuesFound, 0);
    const totalFixed = previous.reduce((sum, r) => sum + r.issuesFixed, 0);
    return \`Iteration \${iteration}: Continue bug hunt. Found \${totalFound} bugs, fixed \${totalFixed}.\`;
  }
};

// Example: Security Audit Loop
const securityAuditLoop: CustomLoop = {
  maxIterations: 5,
  async shouldContinue(iteration, result) {
    // Continue while we find security issues
    return result.issuesFound > 0;
  }
};

// Example: Performance Tuning Loop
const performanceTuningLoop: CustomLoop = {
  maxIterations: 10,
  async shouldContinue(iteration, result) {
    // Continue until performance target is met or no improvements made
    const targetMet = (result.data?.currentMetric as number) >= (result.data?.targetMetric as number);
    const improved = result.issuesFixed > 0;
    return !targetMet && improved;
  }
};
`;

// =============================================================================
// Prompt Builder Functions
// =============================================================================

/**
 * Builds the static section of the prompt (cached across all sessions).
 *
 * This section is identical for every Start-Up Agent invocation,
 * maximizing LLM API prefix cache hits.
 *
 * @param loopDriverCode - Optional custom loop driver code to include
 * @returns Static section of the prompt
 */
export function buildStaticSection(loopDriverCode?: string): string {
  const code = loopDriverCode ?? DEFAULT_LOOP_DRIVER_CODE;

  return `# ===============================================================================
# STATIC SECTION (cached across all sessions)
# ===============================================================================

You are the Start-Up Agent for Agent Harbor's long-horizon task execution system.
Your role is to analyze incoming tasks and select the optimal execution strategy.

${STRATEGY_DOCUMENTATION}

# Loop Driver Framework

Below is the TypeScript loop driver implementation. For CUSTOM strategy,
you can reference this to understand how iteration patterns work.

\`\`\`typescript
${code}
\`\`\`

${OUTPUT_FORMAT_SPECIFICATION}
`;
}

/**
 * Builds the repository context section of the prompt.
 *
 * This section is cached per repository, so multiple tasks in the same
 * repository benefit from cache hits on this section.
 *
 * @param context - Repository context information
 * @returns Repository context section of the prompt
 */
export function buildRepositorySection(context: RepositoryContext): string {
  const languagesList =
    context.languages.length > 0 ? context.languages.join(', ') : 'Not detected';

  const frameworksList =
    context.frameworks.length > 0 ? context.frameworks.join(', ') : 'None detected';

  const statusFilesList =
    context.statusFiles.length > 0
      ? context.statusFiles.map(f => `  - ${f}`).join('\n')
      : '  (none)';

  const patternsList =
    context.patterns && context.patterns.length > 0
      ? context.patterns.map(p => `  - ${p}`).join('\n')
      : '  (none identified)';

  return `# ===============================================================================
# REPOSITORY CONTEXT (cached per repository)
# ===============================================================================

## Repository Structure
${context.structure}

## Languages
${languagesList}

## Frameworks and Tools
${frameworksList}

## Existing Status Files
${statusFilesList}

${context.existingSpecs ? `## Existing Specifications\n${context.existingSpecs}\n` : ''}

## Observed Patterns
${patternsList}
`;
}

/**
 * Builds the task-specific section of the prompt.
 *
 * This section varies for each task and is NOT cached.
 *
 * @param taskPrompt - User's task prompt
 * @returns Task-specific section of the prompt
 */
export function buildTaskSection(taskPrompt: string): string {
  return `# ===============================================================================
# TASK-SPECIFIC SECTION (not cached, varies per session)
# ===============================================================================

## User's Task

${taskPrompt}

# Instructions

1. Analyze the task against the strategy selection criteria above.
2. Consider the repository context and existing infrastructure.
3. Select the most appropriate strategy.
4. Write your decision to /tmp/startup_decision.json.
5. Provide clear reasoning for your choice.

Begin your analysis now.
`;
}

/**
 * Builds the complete Start-Up Agent prompt.
 *
 * The prompt is structured for LLM API cache efficiency:
 * - Static section first (identical across sessions)
 * - Repository context next (same for tasks in same repo)
 * - Task-specific content last (varies per task)
 *
 * @param options - Prompt building options
 * @returns Complete prompt string
 */
export function buildStartupPrompt(options: StartupPromptOptions): string {
  const sections: string[] = [];

  // 1. Static section (always first for cache optimization)
  sections.push(buildStaticSection(options.loopDriverCode));

  // 2. Repository context (if provided)
  if (options.repoContext) {
    sections.push(buildRepositorySection(options.repoContext));
  }

  // 3. Task-specific section (always last)
  sections.push(buildTaskSection(options.taskPrompt));

  return sections.join('\n');
}

/**
 * Builds a minimal repository context from basic information.
 *
 * This is useful when detailed repository scanning is not available
 * or when building prompts for testing.
 *
 * @param workspace - Workspace directory path
 * @param options - Optional context additions
 * @returns Repository context
 */
export function buildMinimalRepositoryContext(
  workspace: string,
  options?: Partial<RepositoryContext>,
): RepositoryContext {
  return {
    structure: options?.structure ?? `Workspace: ${workspace}`,
    languages: options?.languages ?? [],
    frameworks: options?.frameworks ?? [],
    statusFiles: options?.statusFiles ?? [],
    existingSpecs: options?.existingSpecs,
    patterns: options?.patterns,
  };
}

// =============================================================================
// Strategy Detection Helpers
// =============================================================================

/**
 * Patterns that suggest the ONE_OFF strategy.
 */
const ONE_OFF_PATTERNS = [
  /^fix\s+(the\s+)?typo/i,
  /^update\s+(the\s+)?version/i,
  /^add\s+(a\s+)?simple/i,
  /^rename\s+/i,
  /^remove\s+(the\s+)?unused/i,
  /^fix\s+(the\s+)?import/i,
  /^update\s+(the\s+)?readme/i,
  /^change\s+(the\s+)?color/i,
  /^correct\s+/i,
];

/**
 * Patterns that suggest the RESEARCH strategy.
 */
const RESEARCH_PATTERNS = [
  /integrate\s+with\s+/i,
  /implement\s+.*\s+like\s+/i,
  /build\s+.*\s+similar\s+to/i,
  /add\s+support\s+for\s+/i,
  /migrate\s+to\s+/i,
  /upgrade\s+to\s+/i,
  /implement\s+oauth/i,
  /implement\s+sso/i,
  /implement\s+saml/i,
  /implement\s+webauthn/i,
  /implement\s+.*\s+api/i,
];

/**
 * Patterns that suggest the SPEC_WRITING strategy.
 */
const SPEC_WRITING_PATTERNS = [
  /build\s+(a\s+)?new\s+(product|system|platform|service)/i,
  /design\s+(a\s+)?new\s+/i,
  /create\s+(a\s+)?new\s+module/i,
  /architect\s+/i,
  /plan\s+(the\s+)?architecture/i,
  /write\s+(a\s+)?specification/i,
  /write\s+(a\s+)?spec/i,
  /design\s+document/i,
];

/**
 * Patterns that suggest the CUSTOM strategy.
 */
const CUSTOM_PATTERNS = [
  /issue[-\s]+fixing\s+.*campaign/i,
  /dogfooding\s+campaign/i,
  /repeated\s+focused\s+passes/i,
  /until\s+.*\bgreen\b/i,
  /drive\s+.*\b(test|suite|baseline)\b.*\bgreen\b/i,
  /fix\s+all\s+(failing\s+)?(tests|test failures|failures)/i,
  /find\s+(all\s+)?(and\s+fix\s+)?(the\s+)?bugs/i,
  /hunt\s+for\s+bugs/i,
  /security\s+audit/i,
  /security\s+review/i,
  /performance\s+(audit|review|tuning)/i,
  /code\s+(audit|review)/i,
  /find\s+(all\s+)?vulnerabilities/i,
  /scan\s+for\s+/i,
  /check\s+compliance/i,
  /validate\s+(against\s+)?spec/i,
];

/**
 * Provides a hint about which strategy might be appropriate based on the prompt.
 *
 * This is a heuristic helper - the Start-Up Agent makes the final decision.
 *
 * @param taskPrompt - User's task prompt
 * @returns Suggested strategy with confidence, or null if no strong match
 */
export function suggestStrategy(taskPrompt: string): {
  strategy: Strategy;
  confidence: 'low' | 'medium' | 'high';
  reason: string;
} | null {
  // Check SPEC_WRITING patterns first (most specific)
  for (const pattern of SPEC_WRITING_PATTERNS) {
    if (pattern.test(taskPrompt)) {
      return {
        strategy: 'SPEC_WRITING',
        confidence: 'medium',
        reason: 'Task mentions designing or creating a new system/product',
      };
    }
  }

  // Check CUSTOM patterns
  for (const pattern of CUSTOM_PATTERNS) {
    if (pattern.test(taskPrompt)) {
      return {
        strategy: 'CUSTOM',
        confidence: 'medium',
        reason: 'Task involves systematic search or audit-style work',
      };
    }
  }

  // Check RESEARCH patterns
  for (const pattern of RESEARCH_PATTERNS) {
    if (pattern.test(taskPrompt)) {
      return {
        strategy: 'RESEARCH',
        confidence: 'medium',
        reason: 'Task involves integration with external systems or unfamiliar technology',
      };
    }
  }

  // Check ONE_OFF patterns
  for (const pattern of ONE_OFF_PATTERNS) {
    if (pattern.test(taskPrompt)) {
      return {
        strategy: 'ONE_OFF',
        confidence: 'high',
        reason: 'Task appears to be a simple, localized change',
      };
    }
  }

  // Default: suggest PLANNING for longer prompts (likely more complex)
  const wordCount = taskPrompt.split(/\s+/).length;
  if (wordCount > 50) {
    return {
      strategy: 'PLANNING',
      confidence: 'low',
      reason: 'Task description is detailed, suggesting complexity',
    };
  }

  // No strong match
  return null;
}
