/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Typed client for the AREQ ledger and the changes record.
 *
 * The shapes are the ones `ux-changes` proposed to `ux-ledger`
 * (`~/ah/ux-changes-questions.md`, P1); JSON is snake_case like
 * `crates/ah-rest-server/src/review_record.rs`. `changes-mock.ts`
 * implements the same `ChangesApi` until the server routes land.
 */

import { SESSION_CHANGES_PATH } from './changes-config';

export type AreqStage =
  | 'proposed'
  | 'approved'
  | 'planned'
  | 'implemented'
  | 'reviewed'
  | 'merged_into_agents'
  | 'landed_on_mainline'
  | 'shipped'
  | 'rejected'
  | 'superseded'
  | 'withdrawn';

/** FM-AREQ42: the path of the lifecycle, in order. */
export const AREQ_STAGE_ORDER: readonly AreqStage[] = [
  'proposed',
  'approved',
  'planned',
  'implemented',
  'reviewed',
  'merged_into_agents',
  'landed_on_mainline',
  'shipped',
];

export interface MilestoneRef {
  file: string;
  id: string;
}

export interface Areq {
  /** `<NS>-AREQ<n>`, or a provisional `proposal:<slug>` for a proposal. */
  id: string;
  repo: string;
  spec_path: string;
  title: string;
  text: string;
  stage: AreqStage;
  /** RFC 3339 time the AREQ entered its stage. */
  stage_since: string;
  stuck: boolean;
  initiative?: string;
  milestones: MilestoneRef[];
  sessions: string[];
  conversation_id?: string;
  origin?: string;
  reject_reason?: string;
}

export type ChangeStatus = 'added' | 'modified' | 'deleted';
export type FileCategory = 'spec' | 'test' | 'implementation' | 'other';
export type AreqChangeKind = 'added' | 'modified' | 'removed';

export interface FileChange {
  path: string;
  status: ChangeStatus;
  category: FileCategory;
  wide_blast_radius: boolean;
  /** Unified diff for the Code tab, when the server includes it. */
  patch?: string;
}

export interface AreqChange {
  id: string;
  path: string;
  change: AreqChangeKind;
}

/** `review_record.rs::ReviewRecord`. */
export interface ReviewRecord {
  areq_changes: AreqChange[];
  wide_blast_radius: FileChange[];
  spec_files: FileChange[];
  test_files: FileChange[];
  implementation_files: FileChange[];
  other_files: FileChange[];
}

export interface ChangeGroup {
  /** Milestone id (`FM16`) or commit sha. */
  key: string;
  /** Milestone title or commit subject. */
  label: string;
  kind: 'milestone' | 'commit';
  record: ReviewRecord;
}

export type BranchStage = 'working' | 'waiting_for_review' | 'landing';

export interface BranchChanges {
  repo: string;
  branch: string;
  session_id?: string;
  session_alias?: string;
  stage: BranchStage;
  record: ReviewRecord;
  by_milestone: ChangeGroup[];
  by_commit: ChangeGroup[];
}

export interface NeedsYouItem {
  id: string;
  kind: 'feedback' | 'approval';
  session_id: string;
  session_alias?: string;
  title: string;
  question?: string;
  since: string;
}

/** What a page asks the sidebar to show (RS-AREQ10). */
export type ChangesScope =
  | { kind: 'manager'; conversationId?: string }
  | { kind: 'branch'; sessionId: string };

export interface ChangesApi {
  listAreqs(): Promise<Areq[]>;
  approveAreq(id: string): Promise<Areq>;
  rejectAreq(id: string, reason?: string): Promise<Areq>;
  rewordAreq(id: string, text: string): Promise<Areq>;
  /** Every active branch the Manager created (optionally those of one conversation). */
  managerChanges(conversationId?: string): Promise<BranchChanges[]>;
  sessionChanges(sessionId: string): Promise<BranchChanges>;
  needsYou(scope: ChangesScope): Promise<NeedsYouItem[]>;
}

export function emptyReviewRecord(): ReviewRecord {
  return {
    areq_changes: [],
    wide_blast_radius: [],
    spec_files: [],
    test_files: [],
    implementation_files: [],
    other_files: [],
  };
}

export class ChangesApiError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
    this.name = 'ChangesApiError';
  }
}

type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

/** The real client: plain `fetch` against the REST server. */
export function createHttpChangesApi(options?: {
  baseUrl?: string;
  fetchImpl?: FetchLike;
  headers?: () => Record<string, string>;
}): ChangesApi {
  const base = options?.baseUrl ?? '';
  const doFetch: FetchLike = options?.fetchImpl ?? ((input, init) => fetch(input, init));

  async function call<T>(method: string, path: string, body?: unknown): Promise<T> {
    const response = await doFetch(`${base}${path}`, {
      method,
      credentials: 'include',
      headers: {
        Accept: 'application/json',
        ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}),
        ...(options?.headers?.() ?? {}),
      },
      ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
    });
    if (!response.ok) {
      throw new ChangesApiError(
        response.status,
        `${method} ${path} failed with ${response.status}`,
      );
    }
    return (await response.json()) as T;
  }

  const areqPath = (id: string) => `/api/v1/areqs/${encodeURIComponent(id)}`;

  return {
    listAreqs: async () => (await call<{ items: Areq[] }>('GET', '/api/v1/areqs')).items,
    approveAreq: id => call<Areq>('POST', `${areqPath(id)}/approve`, {}),
    rejectAreq: (id, reason) =>
      call<Areq>('POST', `${areqPath(id)}/reject`, reason ? { reason } : {}),
    rewordAreq: (id, text) => call<Areq>('PUT', `${areqPath(id)}/text`, { text }),
    managerChanges: async conversationId =>
      (
        await call<{ branches: BranchChanges[] }>(
          'GET',
          conversationId
            ? `/api/v1/manager/changes?conversation=${encodeURIComponent(conversationId)}`
            : '/api/v1/manager/changes',
        )
      ).branches,
    sessionChanges: sessionId =>
      call<BranchChanges>(
        'GET',
        SESSION_CHANGES_PATH.replace('{id}', encodeURIComponent(sessionId)),
      ),
    needsYou: async scope =>
      (
        await call<{ items: NeedsYouItem[] }>(
          'GET',
          `/api/v1/changes/needs-you?scope=${encodeURIComponent(
            scope.kind === 'manager' ? 'manager' : `session:${scope.sessionId}`,
          )}`,
        )
      ).items,
  };
}
