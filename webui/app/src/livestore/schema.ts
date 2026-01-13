/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// LiveStore schema and events for Agent Harbor WebUI data layer
// Reference: https://livestore.dev/

import { makeSchema, State, Schema } from '@livestore/livestore';

// SQLite table definitions used by materializers and queries
export const drafts = State.SQLite.table({
  name: 'drafts',
  columns: {
    id: State.SQLite.text({ primaryKey: true }),
    prompt: State.SQLite.text({ default: '' }),
    repoMode: State.SQLite.text({ default: 'git' }),
    repoUrl: State.SQLite.text({ nullable: true }),
    repoBranch: State.SQLite.text({ nullable: true }),
    runtimeType: State.SQLite.text({ default: 'devcontainer' }),
    deliveryMode: State.SQLite.text({ default: 'pr' }),
    agentsJson: State.SQLite.text({ default: '[]' }),
    createdAt: State.SQLite.integer({ schema: Schema.DateFromNumber }),
    updatedAt: State.SQLite.integer({ schema: Schema.DateFromNumber }),
    deletedAt: State.SQLite.integer({ nullable: true, schema: Schema.DateFromNumber }),
  },
});

export const sessions = State.SQLite.table({
  name: 'sessions',
  columns: {
    id: State.SQLite.text({ primaryKey: true }),
    status: State.SQLite.text({ default: 'queued' }),
    createdAt: State.SQLite.integer({ schema: Schema.DateFromNumber }),
    prompt: State.SQLite.text({ default: '' }),
    repoUrl: State.SQLite.text({ nullable: true }),
    repoBranch: State.SQLite.text({ nullable: true }),
    agentType: State.SQLite.text({ default: '' }),
    agentVersion: State.SQLite.text({ default: '' }),
    updatedAt: State.SQLite.integer({ schema: Schema.DateFromNumber, nullable: true }),
  },
});

export const sessionEvents = State.SQLite.table({
  name: 'session_events',
  columns: {
    id: State.SQLite.text({ primaryKey: true }), // `${sessionId}:${ts.getTime()}:${type}:${tool_name ?? ''}`
    sessionId: State.SQLite.text({}),
    type: State.SQLite.text({}),
    payloadJson: State.SQLite.text({}),
    ts: State.SQLite.integer({ schema: Schema.DateFromNumber }),
  },
});

// Collected tables
export const tables = { drafts, sessions, sessionEvents };

// Create state using the tables (no custom materializers for now)
export const state = State.SQLite.makeState({ tables, materializers: {} });

// Create schema with state (events can be added later)
export const schema = makeSchema({ state, events: {} });

// Type exports - Simplified types to avoid complex generics
export interface DraftRow {
  id: string;
  prompt: string;
  repoMode: string;
  repoUrl: string | null;
  repoBranch: string | null;
  runtimeType: string;
  deliveryMode: string;
  agentsJson: string;
  createdAt: Date;
  updatedAt: Date;
  deletedAt: Date | null;
}

export interface SessionRow {
  id: string;
  status: string;
  createdAt: Date;
  prompt: string;
  repoUrl: string | null;
  repoBranch: string | null;
  agentType: string;
  agentVersion: string;
  updatedAt: Date | null;
}

export interface SessionEventRow {
  id: string;
  sessionId: string;
  type: string;
  payloadJson: string;
  ts: Date;
}
