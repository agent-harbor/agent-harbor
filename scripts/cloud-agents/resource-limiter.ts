/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Resource Limit Enforcement for Browser Automation
 *
 * Provides resource tracking and limiting to prevent excessive resource usage
 * in cloud coding agent automation (concurrent sessions, memory, duration).
 *
 * Design rationale:
 * - Browser automation is resource-intensive (memory, CPU)
 * - Multiple concurrent sessions can overwhelm the system
 * - Long-running sessions may indicate stuck operations
 * - Resource limits prevent system degradation
 * - Graceful rejection better than system crashes
 *
 * Metrics tracked:
 * - Active session count
 * - Session duration
 * - Memory usage per session
 * - Total system resource usage
 */

/**
 * Session resource information
 */
export interface SessionInfo {
  /** Unique session identifier */
  sessionId: string;

  /** Service name (Jules, Cursor, etc.) */
  service: string;

  /** Session start time */
  startedAt: Date;

  /** Current memory usage estimate (bytes) */
  memoryUsageBytes?: number;

  /** Session metadata */
  metadata?: Record<string, unknown>;
}

/**
 * Resource limit configuration
 */
export interface ResourceLimits {
  /** Maximum concurrent sessions (default: 5) */
  maxConcurrentSessions?: number;

  /** Maximum session duration in milliseconds (default: 1 hour) */
  maxSessionDurationMs?: number;

  /** Maximum memory per session in bytes (default: 500MB) */
  maxMemoryPerSessionBytes?: number;

  /** Maximum total memory for all sessions in bytes (default: 2GB) */
  maxTotalMemoryBytes?: number;

  /** Warning threshold for session duration (default: 80% of max) */
  sessionDurationWarningThreshold?: number;

  /** Warning threshold for memory usage (default: 80% of max) */
  memoryWarningThreshold?: number;
}

/**
 * Default resource limits
 */
export const DEFAULT_RESOURCE_LIMITS: Required<ResourceLimits> = {
  maxConcurrentSessions: 5,
  maxSessionDurationMs: 3600000, // 1 hour
  maxMemoryPerSessionBytes: 524288000, // 500MB
  maxTotalMemoryBytes: 2147483648, // 2GB
  sessionDurationWarningThreshold: 0.8,
  memoryWarningThreshold: 0.8,
};

/**
 * Resource limit check result
 */
export interface ResourceCheckResult {
  /** Whether the operation is allowed */
  allowed: boolean;

  /** Reason if not allowed */
  reason?: string;

  /** Current resource usage stats */
  stats: {
    activeSessions: number;
    totalMemoryBytes: number;
    oldestSessionAge: number;
  };

  /** Warnings (non-blocking) */
  warnings: string[];
}

/**
 * Resource limiter for managing automation sessions
 */
export class ResourceLimiter {
  private sessions: Map<string, SessionInfo> = new Map();
  private limits: Required<ResourceLimits>;

  constructor(limits: ResourceLimits = {}) {
    this.limits = { ...DEFAULT_RESOURCE_LIMITS, ...limits };
  }

  /**
   * Update resource limits
   *
   * @param limits - New limits to apply
   */
  setLimits(limits: Partial<ResourceLimits>): void {
    this.limits = { ...this.limits, ...limits };
  }

  /**
   * Get current resource limits
   *
   * @returns Current limits
   */
  getLimits(): Required<ResourceLimits> {
    return { ...this.limits };
  }

  /**
   * Check if a new session can be created
   *
   * @param _service - Service name for the session (unused, but kept for API consistency)
   * @returns Check result
   */
  canCreateSession(_service: string): ResourceCheckResult {
    const activeSessions = this.sessions.size;
    const warnings: string[] = [];

    // Check concurrent session limit
    if (activeSessions >= this.limits.maxConcurrentSessions) {
      return {
        allowed: false,
        reason: `Maximum concurrent sessions reached (${this.limits.maxConcurrentSessions})`,
        stats: this.getStats(),
        warnings,
      };
    }

    // Check total memory usage
    const totalMemory = this.getTotalMemoryUsage();
    if (totalMemory >= this.limits.maxTotalMemoryBytes) {
      return {
        allowed: false,
        reason: `Maximum total memory reached (${this.formatBytes(this.limits.maxTotalMemoryBytes)})`,
        stats: this.getStats(),
        warnings,
      };
    }

    // Add warnings if approaching limits
    const sessionUtilization = activeSessions / this.limits.maxConcurrentSessions;
    if (sessionUtilization >= this.limits.sessionDurationWarningThreshold) {
      warnings.push(`High session count: ${activeSessions}/${this.limits.maxConcurrentSessions}`);
    }

    const memoryUtilization = totalMemory / this.limits.maxTotalMemoryBytes;
    if (memoryUtilization >= this.limits.memoryWarningThreshold) {
      warnings.push(
        `High memory usage: ${this.formatBytes(totalMemory)}/${this.formatBytes(this.limits.maxTotalMemoryBytes)}`,
      );
    }

    return {
      allowed: true,
      stats: this.getStats(),
      warnings,
    };
  }

  /**
   * Register a new session
   *
   * @param sessionId - Unique session identifier
   * @param service - Service name
   * @param metadata - Optional session metadata
   * @throws Error if session already exists or limits exceeded
   */
  registerSession(sessionId: string, service: string, metadata?: Record<string, unknown>): void {
    if (this.sessions.has(sessionId)) {
      throw new Error(`Session ${sessionId} is already registered`);
    }

    const check = this.canCreateSession(service);
    if (!check.allowed) {
      throw new Error(`Cannot create session: ${check.reason}`);
    }

    this.sessions.set(sessionId, {
      sessionId,
      service,
      startedAt: new Date(),
      metadata,
    });

    // Log warnings if any
    if (check.warnings.length > 0) {
      console.warn(`Session ${sessionId} created with warnings:`, check.warnings);
    }
  }

  /**
   * Update memory usage for a session
   *
   * @param sessionId - Session identifier
   * @param memoryUsageBytes - Current memory usage in bytes
   * @throws Error if session not found or memory limit exceeded
   */
  updateSessionMemory(sessionId: string, memoryUsageBytes: number): void {
    const session = this.sessions.get(sessionId);
    if (!session) {
      throw new Error(`Session ${sessionId} not found`);
    }

    // Check per-session memory limit
    if (memoryUsageBytes > this.limits.maxMemoryPerSessionBytes) {
      throw new Error(
        `Session ${sessionId} exceeded memory limit: ${this.formatBytes(memoryUsageBytes)} > ${this.formatBytes(this.limits.maxMemoryPerSessionBytes)}`,
      );
    }

    // Update session memory
    session.memoryUsageBytes = memoryUsageBytes;

    // Check total memory limit
    const totalMemory = this.getTotalMemoryUsage();
    if (totalMemory > this.limits.maxTotalMemoryBytes) {
      throw new Error(
        `Total memory limit exceeded: ${this.formatBytes(totalMemory)} > ${this.formatBytes(this.limits.maxTotalMemoryBytes)}`,
      );
    }

    // Warn if approaching limit
    const utilization = memoryUsageBytes / this.limits.maxMemoryPerSessionBytes;
    if (utilization >= this.limits.memoryWarningThreshold) {
      console.warn(
        `Session ${sessionId} approaching memory limit: ${this.formatBytes(memoryUsageBytes)} / ${this.formatBytes(this.limits.maxMemoryPerSessionBytes)}`,
      );
    }
  }

  /**
   * Unregister a session
   *
   * @param sessionId - Session identifier
   * @returns true if session was found and removed
   */
  unregisterSession(sessionId: string): boolean {
    return this.sessions.delete(sessionId);
  }

  /**
   * Get information about a session
   *
   * @param sessionId - Session identifier
   * @returns Session info or undefined if not found
   */
  getSession(sessionId: string): SessionInfo | undefined {
    return this.sessions.get(sessionId);
  }

  /**
   * Get all active sessions
   *
   * @returns Array of session information
   */
  getAllSessions(): SessionInfo[] {
    return Array.from(this.sessions.values());
  }

  /**
   * Get sessions for a specific service
   *
   * @param service - Service name
   * @returns Array of session information
   */
  getSessionsByService(service: string): SessionInfo[] {
    return Array.from(this.sessions.values()).filter(s => s.service === service);
  }

  /**
   * Check for sessions that have exceeded duration limits
   *
   * @returns Array of session IDs that exceeded limits
   */
  getExpiredSessions(): string[] {
    const now = Date.now();
    const expired: string[] = [];

    const sessionEntries = Array.from(this.sessions.entries());
    for (const [sessionId, session] of sessionEntries) {
      const duration = now - session.startedAt.getTime();
      if (duration > this.limits.maxSessionDurationMs) {
        expired.push(sessionId);
      }
    }

    return expired;
  }

  /**
   * Cleanup expired sessions
   *
   * @returns Number of sessions cleaned up
   */
  cleanupExpiredSessions(): number {
    const expired = this.getExpiredSessions();
    for (const sessionId of expired) {
      this.sessions.delete(sessionId);
      console.warn(`Cleaned up expired session: ${sessionId}`);
    }
    return expired.length;
  }

  /**
   * Get total memory usage across all sessions
   *
   * @returns Total memory in bytes
   */
  private getTotalMemoryUsage(): number {
    let total = 0;
    const sessionValues = Array.from(this.sessions.values());
    for (const session of sessionValues) {
      total += session.memoryUsageBytes || 0;
    }
    return total;
  }

  /**
   * Get current resource usage statistics
   *
   * @returns Resource stats
   */
  private getStats() {
    const sessions = Array.from(this.sessions.values());
    const now = Date.now();

    let oldestSessionAge = 0;
    if (sessions.length > 0) {
      const ages = sessions.map(s => now - s.startedAt.getTime());
      oldestSessionAge = Math.max(...ages);
    }

    return {
      activeSessions: sessions.length,
      totalMemoryBytes: this.getTotalMemoryUsage(),
      oldestSessionAge,
    };
  }

  /**
   * Format bytes as human-readable string
   *
   * @param bytes - Number of bytes
   * @returns Formatted string (e.g., "1.5 GB")
   */
  private formatBytes(bytes: number): string {
    const units = ['B', 'KB', 'MB', 'GB'];
    let value = bytes;
    let unitIndex = 0;

    while (value >= 1024 && unitIndex < units.length - 1) {
      value /= 1024;
      unitIndex++;
    }

    return `${value.toFixed(1)} ${units[unitIndex]}`;
  }

  /**
   * Print resource usage summary
   */
  printSummary(): void {
    const stats = this.getStats();

    console.log('\n=== Resource Usage Summary ===\n');
    console.log(`Active sessions: ${stats.activeSessions}/${this.limits.maxConcurrentSessions}`);
    console.log(
      `Total memory: ${this.formatBytes(stats.totalMemoryBytes)}/${this.formatBytes(this.limits.maxTotalMemoryBytes)}`,
    );
    console.log(`Oldest session age: ${(stats.oldestSessionAge / 1000).toFixed(1)}s`);

    if (this.sessions.size > 0) {
      console.log('\nActive sessions:');
      const sessionValues = Array.from(this.sessions.values());
      for (const session of sessionValues) {
        const age = Date.now() - session.startedAt.getTime();
        const memory = session.memoryUsageBytes
          ? this.formatBytes(session.memoryUsageBytes)
          : 'N/A';
        console.log(
          `  ${session.sessionId} (${session.service}): ${(age / 1000).toFixed(1)}s, ${memory}`,
        );
      }
    }

    console.log('');
  }
}

/**
 * Global resource limiter instance
 *
 * Use this singleton for managing resources across the application.
 */
export const globalResourceLimiter = new ResourceLimiter();
