/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// LiveStore schema and events for Agent Harbor WebUI data layer
// Reference: https://livestore.dev/

import { makeSchema, State, Schema, Events } from '@livestore/livestore';

// ============================================================================
// Table Definitions
// ============================================================================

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
    id: State.SQLite.text({ primaryKey: true }),
    sessionId: State.SQLite.text({}),
    type: State.SQLite.text({}),
    payloadJson: State.SQLite.text({}),
    ts: State.SQLite.integer({ schema: Schema.DateFromNumber }),
  },
});

// Collected tables
export const tables = { drafts, sessions, sessionEvents };

// ============================================================================
// Event Definitions
// ============================================================================

export const events = {
  // Draft events
  draftCreated: Events.synced({
    name: 'v1.DraftCreated',
    schema: Schema.Struct({
      id: Schema.String,
      prompt: Schema.String,
      repoMode: Schema.String,
      repoUrl: Schema.NullOr(Schema.String),
      repoBranch: Schema.NullOr(Schema.String),
      runtimeType: Schema.String,
      deliveryMode: Schema.String,
      agentsJson: Schema.String,
      createdAt: Schema.DateFromNumber,
      updatedAt: Schema.DateFromNumber,
    }),
  }),

  draftUpdated: Events.synced({
    name: 'v1.DraftUpdated',
    schema: Schema.Struct({
      id: Schema.String,
      prompt: Schema.optional(Schema.String),
      repoMode: Schema.optional(Schema.String),
      repoUrl: Schema.optional(Schema.NullOr(Schema.String)),
      repoBranch: Schema.optional(Schema.NullOr(Schema.String)),
      runtimeType: Schema.optional(Schema.String),
      deliveryMode: Schema.optional(Schema.String),
      agentsJson: Schema.optional(Schema.String),
      updatedAt: Schema.DateFromNumber,
    }),
  }),

  draftDeleted: Events.synced({
    name: 'v1.DraftDeleted',
    schema: Schema.Struct({
      id: Schema.String,
      deletedAt: Schema.DateFromNumber,
    }),
  }),

  // Session events
  sessionCreated: Events.synced({
    name: 'v1.SessionCreated',
    schema: Schema.Struct({
      id: Schema.String,
      prompt: Schema.String,
      repoUrl: Schema.NullOr(Schema.String),
      repoBranch: Schema.NullOr(Schema.String),
      agentType: Schema.String,
      agentVersion: Schema.String,
      status: Schema.String,
      createdAt: Schema.DateFromNumber,
    }),
  }),

  sessionStatusChanged: Events.synced({
    name: 'v1.SessionStatusChanged',
    schema: Schema.Struct({
      id: Schema.String,
      status: Schema.String,
      updatedAt: Schema.DateFromNumber,
    }),
  }),
};

// ============================================================================
// Materializers - Map events to SQLite mutations
// ============================================================================

const materializers = State.SQLite.materializers(events, {
  'v1.DraftCreated': ({
    id,
    prompt,
    repoMode,
    repoUrl,
    repoBranch,
    runtimeType,
    deliveryMode,
    agentsJson,
    createdAt,
    updatedAt,
  }) =>
    drafts.insert({
      id,
      prompt,
      repoMode,
      repoUrl,
      repoBranch,
      runtimeType,
      deliveryMode,
      agentsJson,
      createdAt,
      updatedAt,
      deletedAt: null,
    }),

  'v1.DraftUpdated': ({ id, updatedAt, ...updates }) =>
    drafts.update({
      where: { id },
      set: {
        ...updates,
        updatedAt,
      },
    }),

  'v1.DraftDeleted': ({ id, deletedAt }) =>
    drafts.update({
      where: { id },
      set: { deletedAt },
    }),

  'v1.SessionCreated': ({
    id,
    prompt,
    repoUrl,
    repoBranch,
    agentType,
    agentVersion,
    status,
    createdAt,
  }) =>
    sessions.insert({
      id,
      prompt,
      repoUrl,
      repoBranch,
      agentType,
      agentVersion,
      status,
      createdAt,
      updatedAt: null,
    }),

  'v1.SessionStatusChanged': ({ id, status, updatedAt }) =>
    sessions.update({
      where: { id },
      set: { status, updatedAt },
    }),
});

// Create state using the tables and materializers
export const state = State.SQLite.makeState({ tables, materializers });

// Create schema with state and events
export const schema = makeSchema({ state, events });

// ============================================================================
// Type Exports
// ============================================================================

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

// ============================================================================
// Helper Queries
// ============================================================================

/** Query to get all non-deleted drafts, ordered by creation date (newest first) */
export const activeDraftsQuery = drafts
  .select()
  .where({ deletedAt: null })
  .orderBy('createdAt', 'desc');

/** Query to get all sessions, ordered by creation date (newest first) */
export const allSessionsQuery = sessions.select().orderBy('createdAt', 'desc');

/** Query to get a single draft by ID */
export const draftByIdQuery = (id: string) =>
  drafts.select().where({ id, deletedAt: null }).limit(1);

/** Query to get a single session by ID */
export const sessionByIdQuery = (id: string) => sessions.select().where({ id }).limit(1);
