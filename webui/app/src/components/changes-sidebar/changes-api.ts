/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Typed client for the AREQ ledger and the changes record.
 *
 * The shapes are the ones `ux-changes` proposed to `ux-ledger`
 * (`~/ah/ux-changes-questions.md`, P1); JSON is snake_case like
 * `crates/ah-rest-server/src/review_record.rs`. Storybook injects the stand-in
 * (`stand-ins/changes.ts`) that implements the same `ChangesApi`.
 */

import { SESSION_CHANGES_PATH } from './changes-config.js';
import { createHttpUiActionsApi, type UiActionsApi } from './ui-actions.js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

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
  title?: string;
  status?: string;
}

export type LandingState = 'pending' | 'queued' | 'landed' | 'pr_open' | 'merged' | 'failed';

export interface AreqApproval {
  at: string;
  /** The number approval assigned (proposals). */
  assignedId?: string | null;
  landing?: {
    state: LandingState;
    repo: string;
    branch?: string | null;
    /** `session`: the session holding the card applied it (UIA-AREQ12). */
    via: 'land_queue' | 'pull_request' | 'session';
    url?: string | null;
    message?: string | null;
  } | null;
}

/**
 * `ux-ledger`'s `AreqEntry` (`~/ah/ux-ledger-api.md` §1, authoritative): camelCase.
 * `key` is `<repo>:<ID>`, or `<repo>:<ID>@<branch>` while the card edit sits on its one-commit
 * `areq/<kind>-<id>` branch (5a439e4560: no `proposal:<slug>` form); URL-encode it.
 */
export interface Areq {
  key: string;
  /** Always set since 5a439e4560; `null` only from a pre-card ledger. */
  id: string | null;
  namespace?: string;
  repo: string;
  /** The governing spec file; `null` when the ledger does not know it. */
  specPath: string | null;
  title: string;
  text: string;
  stage: AreqStage;
  /** RFC 3339; `null` when unknown. */
  stageSince: string | null;
  stuck: boolean;
  supersededBy?: string | null;
  global?: boolean;
  branches?: string[];
  milestones: MilestoneRef[];
  sessions: string[];
  /** ux-ledger 2ce74a0845: the active branch (`branch:<name>`); replaces `initiative`. */
  activeBranch?: string | null;
  /** Pre-rename ledgers: read through `areqActiveBranch`. */
  initiative?: string | null;
  conversationId?: string | null;
  origin?: string | null;
  approval?: AreqApproval | null;
  rejection?: { reason?: string | null; at: string } | null;
}

export interface AreqList {
  /** Changes whenever any entry changes; clients poll and compare. */
  revision: string;
  computedAt?: string;
  complete?: boolean;
  errors?: { repo: string; message: string }[];
  items: Areq[];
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
  /**
   * One line on what a spec file's change does (the Spec Changes tab). Absent
   * from the server's record; `specSummary` derives one from its AREQ changes
   * and its diff when a source does not write it.
   */
  summary?: string;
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
  sessionId?: string | null;
  sessionAlias?: string | null;
  stage: BranchStage;
  /** `review_record.rs`'s record; its shipped fields stay snake_case. */
  record: ReviewRecord;
  byMilestone: ChangeGroup[];
  byCommit: ChangeGroup[];
}

export type VerificationStatus = 'passing' | 'failing' | 'pending';

/** One `*** Verification` entry of a milestone (RS-AREQ5). */
export interface VerificationEntry {
  name: string;
  description?: string;
  status: VerificationStatus;
  /** The test's file, repository-relative. */
  file?: string;
  /** The scope's changes add this test (RS-AREQ9: "the tests the changes add marked as added"). */
  added?: boolean;
}

/**
 * One milestone as the Tests and Implementation Details tabs show it
 * (RS-AREQ5, RS-AREQ6): read from the milestones file the scope changes.
 */
export interface MilestoneReview {
  /** The milestones file, repository-relative. */
  file: string;
  /** `FM16`, `M3`. */
  id: string;
  title: string;
  status: string;
  /** The branch it was read from (the Manager scope has several). */
  branch?: string;
  verifications: VerificationEntry[];
  /** `*** Implementation Details`, as written. */
  implementationDetails: string;
  /** `*** Key Source Files`, repository-relative paths. */
  keySourceFiles: string[];
}

export interface NeedsYouItem {
  id: string;
  kind: 'feedback' | 'approval';
  sessionId: string;
  sessionAlias?: string | null;
  title: string;
  question?: string;
  since: string;
}

/** What a page asks the sidebar to show (RS-AREQ10). */
export type ChangesScope =
  | { kind: 'manager'; conversationId?: string }
  | { kind: 'branch'; sessionId: string };

export interface ChangesApi {
  listAreqs(): Promise<AreqList>;
  approveAreq(key: string, reworded?: { title?: string; text?: string }): Promise<Areq>;
  rejectAreq(key: string, reason?: string): Promise<Areq>;
  /** Reword in place (`PATCH`); allowed while the AREQ is proposed. */
  rewordAreq(key: string, patch: { title?: string; text?: string }): Promise<Areq>;
  /** Every active branch the Manager created (optionally those of one conversation). */
  managerChanges(conversationId?: string): Promise<BranchChanges[]>;
  sessionChanges(sessionId: string): Promise<BranchChanges>;
  needsYou(scope: ChangesScope): Promise<NeedsYouItem[]>;
  /**
   * Sends an operator turn to the Manager (a range comment on an AREQ or a diff):
   * `POST /api/v1/manager/conversations/{id}/turns {text}` into the conversation the
   * AREQ came from, or `POST /api/v1/manager/conversations {message}` to start one
   * when there is none. Optional so a wrapper client that predates it still types;
   * the sidebar then uses the REST route directly (`sendToManagerOverHttp`).
   */
  sendToManager?(input: ManagerCommentInput): Promise<ManagerCommentResult>;
  /**
   * The milestones of the scope's branches, with their Verification entries and
   * Implementation Details (the Tests and Implementation Details tabs). Absent:
   * those tabs list the changed files alone.
   */
  milestoneReviews?(branches: readonly BranchChanges[]): Promise<MilestoneReview[]>;
  /** `GET /api/v1/tasks/{id}/review-record` (RS-AREQ7): one task's record, ungrouped. */
  reviewRecord?(taskId: string): Promise<ReviewRecord>;
  /**
   * One file of a session's workspace as text (the session file route,
   * `GET /api/v1/sessions/{id}/files/content/*path`): the Specs tab's
   * renderers read the spec documents with it
   * (specs/Specialized-Spec-Renderers.md SSR-AREQ6). Absent: a document shows
   * what the record's patches carry (an added file whole, a modified one as
   * its diff).
   */
  readFile?(sessionId: string, path: string): Promise<string>;
  /**
   * The UI action service (specs/UI-Actions-On-Session-Files.md): a feature's
   * priority or status, an AREQ's approval, rejection or rewording, applied to
   * the session's file by the process that holds the session. Absent (a
   * wrapper client that predates it): catalog fields are read-only and the
   * AREQ card uses the AREQ methods above.
   */
  actions?: UiActionsApi;
}

export interface ManagerCommentInput {
  /** The conversation to post into; absent or `null` starts a new conversation. */
  conversationId?: string | null;
  /** The operator turn, Markdown (`managerCommentText`). */
  text: string;
}

export interface ManagerCommentResult {
  /** The conversation the turn landed in (the new one, when one was started). */
  conversationId: string;
  /** The posted turn's `seq`, when the server answered with it. */
  seq?: number;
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

/** The two Manager-conversation routes a range comment uses (ux-ledger API v1.1 §2). */
export async function sendToManagerOverHttp(
  input: ManagerCommentInput,
  call: <T>(method: string, path: string, body?: unknown) => Promise<T>,
): Promise<ManagerCommentResult> {
  if (input.conversationId) {
    const turn = await call<{ seq?: number }>(
      'POST',
      `/api/v1/manager/conversations/${encodeURIComponent(input.conversationId)}/turns`,
      { text: input.text },
    );
    return {
      conversationId: input.conversationId,
      ...(typeof turn?.seq === 'number' ? { seq: turn.seq } : {}),
    };
  }
  const conversation = await call<{ id: string }>('POST', '/api/v1/manager/conversations', {
    message: input.text,
  });
  return { conversationId: conversation.id };
}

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
      const status = response.status;
      throw new ChangesApiError(
        status,
        format(
          t({
            comment: 'method: an HTTP method; path: a REST route; status: an HTTP status code',
          })`${method} ${path} failed with ${status}`,
        ),
      );
    }

    return (await response.json()) as T;
  }

  const areqPath = (key: string) => `/api/v1/areqs/${encodeURIComponent(key)}`;

  return {
    listAreqs: () => call<AreqList>('GET', '/api/v1/areqs'),
    approveAreq: (key, reworded) => call<Areq>('POST', `${areqPath(key)}/approve`, reworded ?? {}),
    rejectAreq: (key, reason) =>
      call<Areq>('POST', `${areqPath(key)}/reject`, reason ? { reason } : {}),
    rewordAreq: (key, patch) => call<Areq>('PATCH', areqPath(key), patch),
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
    sendToManager: input => sendToManagerOverHttp(input, call),
    reviewRecord: taskId =>
      call<ReviewRecord>('GET', `/api/v1/tasks/${encodeURIComponent(taskId)}/review-record`),
    actions: createHttpUiActionsApi(options),
  };
}
