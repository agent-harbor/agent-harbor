/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Context Tracker — tracks which files have been included in the agent's
 * context window to avoid sending duplicate content.
 */

import { createHash } from 'node:crypto';

export interface ContextFileEntry {
  path: string;
  contentHash: string;
  reason: 'requested' | 'agents_md' | 'referenced_guide';
  addedAtTurn: number;
}

export class ContextTracker {
  private included: Map<string, ContextFileEntry> = new Map();
  private currentTurn: number = 0;

  /** Set the current turn number */
  setTurn(turn: number): void {
    this.currentTurn = turn;
  }

  /** Check if file is already in context with same content */
  isIncluded(path: string, content: string): boolean {
    const existing = this.included.get(path);
    if (!existing) return false;
    return existing.contentHash === hashContent(content);
  }

  /** Track a file as included. Returns false if already included with same content. */
  track(path: string, content: string, reason: ContextFileEntry['reason']): boolean {
    const hash = hashContent(content);
    const existing = this.included.get(path);
    if (existing && existing.contentHash === hash) return false;
    this.included.set(path, { path, contentHash: hash, reason, addedAtTurn: this.currentTurn });
    return true; // new or modified
  }

  /** Remove a file from tracking */
  remove(path: string): boolean {
    return this.included.delete(path);
  }

  /** Get all tracked files */
  getIncludedFiles(): ContextFileEntry[] {
    return Array.from(this.included.values());
  }

  /** Get count of tracked files */
  get size(): number {
    return this.included.size;
  }

  /** Serialize for persistence in harness state */
  serialize(): Record<string, unknown> {
    return {
      files: Array.from(this.included.entries()),
      currentTurn: this.currentTurn,
    };
  }

  /** Restore from serialized state */
  static deserialize(data: Record<string, unknown>): ContextTracker {
    const tracker = new ContextTracker();
    if (Array.isArray(data['files'])) {
      for (const [path, entry] of data['files'] as Array<[string, ContextFileEntry]>) {
        tracker.included.set(path, entry);
      }
    }
    if (typeof data['currentTurn'] === 'number') {
      tracker.currentTurn = data['currentTurn'];
    }
    return tracker;
  }
}

function hashContent(content: string): string {
  return createHash('sha256').update(content).digest('hex').slice(0, 16);
}
