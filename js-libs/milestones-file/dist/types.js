/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Type definitions for org-mode milestone files.
 *
 * Milestone files are used to track progress on multi-milestone projects.
 * They follow the org-mode format with specific sections and properties.
 *
 * @see specs/Public/Milestones-Files.md
 */
// =============================================================================
// Error Types
// =============================================================================
/**
 * Error thrown when parsing a milestone file fails.
 */
export class StatusFileParseError extends Error {
    line;
    context;
    name = 'StatusFileParseError';
    /**
     * Creates a new parse error.
     *
     * @param message - Human-readable error message
     * @param line - Line number where the error occurred (1-indexed)
     * @param context - Additional context about the error
     */
    constructor(message, line, context) {
        super(line ? `Line ${line}: ${message}` : message);
        this.line = line;
        this.context = context;
        if (Error.captureStackTrace) {
            Error.captureStackTrace(this, StatusFileParseError);
        }
    }
}
//# sourceMappingURL=types.js.map