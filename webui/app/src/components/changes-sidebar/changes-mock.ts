/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * In-memory `ChangesApi` for the demo, Storybook and tests, until
 * `ux-ledger`'s REST routes land. Mutations (approve, reject, reword) act on
 * the in-memory ledger, so a click-through behaves like the real thing.
 */

import {
  emptyReviewRecord,
  type Areq,
  type BranchChanges,
  type ChangesApi,
  type ChangesScope,
  type FileChange,
  type NeedsYouItem,
  type ReviewRecord,
} from './changes-api';

const DAY = 24 * 3600 * 1000;

function ago(ms: number, now: number): string {
  return new Date(now - ms).toISOString();
}

function file(
  path: string,
  category: FileChange['category'],
  status: FileChange['status'] = 'modified',
  patch?: string,
  wide = false,
): FileChange {
  return {
    path,
    status,
    category,
    wide_blast_radius: wide,
    ...(patch ? { patch } : {}),
  };
}

function record(parts: Partial<ReviewRecord>): ReviewRecord {
  return { ...emptyReviewRecord(), ...parts };
}

const SAMPLE_PATCH = `@@ -10,6 +10,9 @@
 export function sidebarTabs() {
-  return ['spec', 'tests', 'implementation', 'code'];
+  return ['areqs', 'spec', 'tests', 'implementation', 'code'];
 }
`;

export interface MockChangesFixture {
  areqs: Areq[];
  branches: BranchChanges[];
  needsYou: NeedsYouItem[];
}

export function createMockFixture(now: number = Date.now()): MockChangesFixture {
  const areqs: Areq[] = [
    {
      id: 'proposal:operator-notified-on-stuck-plans',
      repo: 'agent-harbor',
      spec_path: 'specs/Manager-Agent.md',
      title: 'A plan waiting on an approval is raised to the operator',
      text: 'A plan that cites an approved AREQ and waits on an approval for more than three days is raised in the conversation it came from.',
      stage: 'proposed',
      stage_since: ago(2 * 3600 * 1000, now),
      stuck: false,
      sessions: [],
      milestones: [],
      conversation_id: 'conv-ledger',
      origin: '"quite often the plan gets stuck in a session somewhere waiting for approval"',
    },
    {
      id: 'proposal:sidebar-follows-page-scope',
      repo: 'agent-harbor',
      spec_path: 'specs/Task-Details-Review-Sidebar.md',
      title: 'The changes sidebar follows the page scope',
      text: 'The sidebar groups changes by active branch on the Manager conversation and by milestone on a branch session.',
      stage: 'proposed',
      stage_since: ago(30 * 60 * 1000, now),
      stuck: false,
      sessions: [],
      milestones: [],
      conversation_id: 'conv-home',
    },
    {
      id: 'FM-AREQ41',
      repo: 'agent-harbor',
      spec_path: 'specs/Manager-Agent.md',
      title: 'AREQs are found in every spec file of every workspace repository',
      text: 'The ledger reads committed AREQs, AREQs on a branch and proposals.',
      stage: 'approved',
      stage_since: ago(1 * DAY, now),
      stuck: false,
      initiative: 'Manager UX',
      milestones: [
        { file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org', id: 'FM15' },
      ],
      sessions: ['ux-ledger'],
      conversation_id: 'conv-ledger',
    },
    {
      id: 'FM-AREQ44',
      repo: 'agent-harbor',
      spec_path: 'specs/Manager-Agent.md',
      title: 'The undelivered inventory',
      text: 'Every approved AREQ not yet shipped is in the inventory, grouped by stage and initiative.',
      stage: 'planned',
      stage_since: ago(4 * DAY, now),
      stuck: true,
      initiative: 'Manager UX',
      milestones: [
        { file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org', id: 'FM16' },
      ],
      sessions: ['ux-changes', 'ux-ledger'],
    },
    {
      id: 'RS-AREQ7',
      repo: 'agent-harbor',
      spec_path: 'specs/Task-Details-Review-Sidebar.md',
      title: 'The TUI prints the same record',
      text: 'The TUI changes pane prints the same review record.',
      stage: 'implemented',
      stage_since: ago(5 * 3600 * 1000, now),
      stuck: false,
      initiative: 'Review Sidebar',
      milestones: [{ file: 'milestones/Task-Details-Review-Sidebar.milestones.org', id: 'RS4' }],
      sessions: [],
    },
    {
      id: 'WHOME-AREQ1',
      repo: 'agent-harbor',
      spec_path: 'specs/WebUI-PRD.md',
      title: 'The home page is a conversation with the Manager',
      text: 'The default route is the chat-centric home page.',
      stage: 'planned',
      stage_since: ago(DAY, now),
      stuck: false,
      initiative: 'Manager UX',
      milestones: [
        { file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org', id: 'FM18' },
      ],
      sessions: ['ux-home'],
    },
    {
      id: 'FM-AREQ10',
      repo: 'agent-harbor',
      spec_path: 'specs/Manager-Agent.md',
      title: 'A shipped requirement',
      text: 'Already in a release; never shown as undelivered.',
      stage: 'shipped',
      stage_since: ago(20 * DAY, now),
      stuck: false,
      milestones: [],
      sessions: [],
    },
  ];

  const sidebarSpec = file(
    'specs/Task-Details-Review-Sidebar.md',
    'spec',
    'modified',
    undefined,
    true,
  );
  const branches: BranchChanges[] = [
    {
      repo: 'agent-harbor',
      branch: 'ux-changes',
      session_alias: 'ux-changes',
      stage: 'working',
      record: record({
        areq_changes: [
          { id: 'RS-AREQ9', path: 'specs/Task-Details-Review-Sidebar.md', change: 'added' },
          { id: 'RS-AREQ10', path: 'specs/Task-Details-Review-Sidebar.md', change: 'added' },
        ],
        wide_blast_radius: [sidebarSpec],
        spec_files: [sidebarSpec],
        test_files: [
          file(
            'webui/app/src/components/changes-sidebar/__tests__/changes-vm.test.ts',
            'test',
            'added',
          ),
        ],
        implementation_files: [
          file('webui/app/src/components/changes-sidebar/changes-vm.ts', 'implementation', 'added'),
        ],
        other_files: [
          file(
            'webui/app/src/components/changes-sidebar/ChangesSidebar.tsx',
            'other',
            'added',
            SAMPLE_PATCH,
          ),
        ],
      }),
      by_milestone: [
        {
          key: 'FM16',
          label: 'The changes sidebar: AREQs category, scopes, approve and reword',
          kind: 'milestone',
          record: record({
            areq_changes: [
              { id: 'RS-AREQ9', path: 'specs/Task-Details-Review-Sidebar.md', change: 'added' },
            ],
            wide_blast_radius: [sidebarSpec],
            spec_files: [sidebarSpec],
            test_files: [
              file(
                'webui/app/src/components/changes-sidebar/__tests__/changes-vm.test.ts',
                'test',
                'added',
              ),
            ],
            implementation_files: [
              file(
                'webui/app/src/components/changes-sidebar/changes-vm.ts',
                'implementation',
                'added',
              ),
            ],
            other_files: [
              file(
                'webui/app/src/components/changes-sidebar/ChangesSidebar.tsx',
                'other',
                'added',
                SAMPLE_PATCH,
              ),
            ],
          }),
        },
      ],
      by_commit: [
        {
          key: 'a1b2c3d4e5f6',
          label: 'feat(webui): changes sidebar view-model',
          kind: 'commit',
          record: record({
            implementation_files: [
              file(
                'webui/app/src/components/changes-sidebar/changes-vm.ts',
                'implementation',
                'added',
              ),
            ],
          }),
        },
        {
          key: '0f9e8d7c6b5a',
          label: 'docs(specs): changes sidebar scopes',
          kind: 'commit',
          record: record({
            areq_changes: [
              { id: 'RS-AREQ9', path: 'specs/Task-Details-Review-Sidebar.md', change: 'added' },
            ],
            spec_files: [sidebarSpec],
          }),
        },
      ],
    },
    {
      repo: 'agent-harbor',
      branch: 'ux-home',
      session_alias: 'ux-home',
      stage: 'waiting_for_review',
      record: record({
        areq_changes: [{ id: 'WHOME-AREQ1', path: 'specs/WebUI-PRD.md', change: 'modified' }],
        spec_files: [file('specs/WebUI-PRD.md', 'spec')],
        test_files: [file('webui/e2e-tests/tests/home-conversation.spec.ts', 'test', 'added')],
        implementation_files: [
          file('webui/app/src/routes/(app)/home.tsx', 'implementation', 'added'),
        ],
      }),
      by_milestone: [],
      by_commit: [],
    },
    {
      repo: 'agent-harbor',
      branch: 'ux-ledger',
      session_alias: 'ux-ledger',
      stage: 'landing',
      record: record({
        areq_changes: [{ id: 'FM-AREQ41', path: 'specs/Manager-Agent.md', change: 'modified' }],
        implementation_files: [file('crates/ah-areq-ledger/src/lib.rs', 'implementation', 'added')],
        test_files: [
          file('crates/ah-areq-ledger/tests/rebuild_equals_incremental.rs', 'test', 'added'),
        ],
      }),
      by_milestone: [],
      by_commit: [],
    },
  ];

  const needsYou: NeedsYouItem[] = [
    {
      id: 'fb-1',
      kind: 'feedback',
      session_id: 'ux-ledger',
      session_alias: 'ux-ledger',
      title: 'Where should the AREQ record store live?',
      question: '.ah/areqs in the workspace root repository, or per-repository?',
      since: ago(40 * 60 * 1000, now),
    },
  ];

  return { areqs, branches, needsYou };
}

export interface MockChangesOptions {
  fixture?: MockChangesFixture;
  /** Simulated latency per call, in ms (default 0). */
  latencyMs?: number;
}

export function createMockChangesApi(options?: MockChangesOptions): ChangesApi & {
  /** Test hook: the current in-memory ledger. */
  readonly state: MockChangesFixture;
} {
  const state = structuredClone(options?.fixture ?? createMockFixture());
  const delay = <T>(value: T): Promise<T> =>
    options?.latencyMs
      ? new Promise(resolve => setTimeout(() => resolve(value), options.latencyMs))
      : Promise.resolve(value);

  const find = (id: string): Areq => {
    const found = state.areqs.find(a => a.id === id);
    if (!found) throw new Error(`unknown AREQ ${id}`);
    return found;
  };

  return {
    state,
    listAreqs: () => delay(structuredClone(state.areqs)),
    approveAreq: id => {
      const areq = find(id);
      areq.stage = 'approved';
      areq.stage_since = new Date().toISOString();
      return delay(structuredClone(areq));
    },
    rejectAreq: (id, reason) => {
      const areq = find(id);
      areq.stage = 'rejected';
      areq.stage_since = new Date().toISOString();
      if (reason) areq.reject_reason = reason;
      return delay(structuredClone(areq));
    },
    rewordAreq: (id, text) => {
      const areq = find(id);
      areq.text = text;
      return delay(structuredClone(areq));
    },
    // The mock does not model per-conversation branches: the filter is accepted and ignored.
    managerChanges: () => delay(structuredClone(state.branches)),
    sessionChanges: sessionId => {
      const found =
        state.branches.find(b => b.session_id === sessionId || b.session_alias === sessionId) ??
        state.branches[0];
      if (!found) return Promise.reject(new Error(`no branch for ${sessionId}`));
      return delay(structuredClone(found));
    },
    needsYou: (_scope: ChangesScope) => delay(structuredClone(state.needsYou)),
  };
}
