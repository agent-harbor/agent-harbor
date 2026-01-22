/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Error types for the Agent Harbor REST API client.
 *
 * Provides structured error handling for API operations.
 */
/**
 * API error response structure.
 *
 * Follows RFC 7807 Problem Details for HTTP APIs.
 * @see https://datatracker.ietf.org/doc/html/rfc7807
 */
export interface ApiError {
    /** A URI reference identifying the problem type */
    type: string;
    /** Short, human-readable summary of the problem */
    title: string;
    /** HTTP status code */
    status: number;
    /** Human-readable explanation of the problem */
    detail: string;
    /** Field-specific validation errors */
    errors?: Record<string, string[]>;
}
/**
 * Custom error class for API errors.
 *
 * Wraps the API error response with additional context and provides
 * methods for error inspection.
 *
 * @example
 * ```typescript
 * try {
 *   await client.createTask(data);
 * } catch (error) {
 *   if (error instanceof ApiClientError) {
 *     console.error(`API Error: ${error.message}`);
 *     console.error(`Status: ${error.status}`);
 *     if (error.hasValidationErrors()) {
 *       console.error('Validation errors:', error.apiError?.errors);
 *     }
 *   }
 * }
 * ```
 */
export declare class ApiClientError extends Error {
    readonly status: number;
    readonly apiError?: ApiError | undefined;
    /** Error name for instanceof checks */
    readonly name = "ApiClientError";
    /**
     * Creates a new API client error.
     *
     * @param message - Human-readable error message
     * @param status - HTTP status code
     * @param apiError - Parsed API error response (if available)
     */
    constructor(message: string, status: number, apiError?: ApiError | undefined);
    /**
     * Creates an ApiClientError from a failed fetch response.
     *
     * Attempts to parse the response body as JSON to extract error details.
     *
     * @param response - The failed fetch Response object
     * @returns ApiClientError instance
     */
    static fromResponse(response: Response): Promise<ApiClientError>;
    /**
     * Returns whether this error is due to a client-side issue (4xx status).
     */
    isClientError(): boolean;
    /**
     * Returns whether this error is due to a server-side issue (5xx status).
     */
    isServerError(): boolean;
    /**
     * Returns whether this error includes field validation errors.
     */
    hasValidationErrors(): boolean;
    /**
     * Gets validation errors for a specific field.
     *
     * @param field - Field name to get errors for
     * @returns Array of error messages for the field, or empty array if none
     */
    getFieldErrors(field: string): string[];
    /**
     * Returns whether the error indicates the resource was not found.
     */
    isNotFound(): boolean;
    /**
     * Returns whether the error indicates unauthorized access.
     */
    isUnauthorized(): boolean;
    /**
     * Returns whether the error indicates forbidden access.
     */
    isForbidden(): boolean;
    /**
     * Returns whether the error indicates a rate limit was exceeded.
     */
    isRateLimited(): boolean;
    /**
     * Converts the error to a plain object for serialization.
     */
    toJSON(): {
        name: string;
        message: string;
        status: number;
        apiError?: ApiError;
    };
}
/**
 * Error thrown when a network request times out.
 */
export declare class TimeoutError extends Error {
    readonly timeoutMs: number;
    readonly name = "TimeoutError";
    /**
     * Creates a new timeout error.
     *
     * @param message - Human-readable error message
     * @param timeoutMs - The timeout duration that was exceeded
     */
    constructor(message: string, timeoutMs: number);
}
/**
 * Error thrown when a network request fails (e.g., DNS failure, connection refused).
 */
export declare class NetworkError extends Error {
    readonly name = "NetworkError";
    /** The underlying error that caused this failure */
    readonly underlyingError: Error | undefined;
    /**
     * Creates a new network error.
     *
     * @param message - Human-readable error message
     * @param underlyingError - The underlying error that caused this failure
     */
    constructor(message: string, underlyingError?: Error | undefined);
}
//# sourceMappingURL=errors.d.ts.map