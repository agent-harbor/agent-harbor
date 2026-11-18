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
      key: 'proposal:operator-notified-on-stuck-plans',
      id: null,
      repo: 'agent-harbor',
      specPath: 'specs/Manager-Agent.md',
      title: 'A plan waiting on an approval is raised to the operator',
      text: 'A plan that cites an approved AREQ and waits on an approval for more than three days is raised in the conversation it came from.',
      stage: 'proposed',
      stageSince: ago(2 * 3600 * 1000, now),
      stuck: false,
      sessions: [],
      milestones: [],
      conversationId: 'conv-ledger',
      origin: '"quite often the plan gets stuck in a session somewhere waiting for approval"',
    },
    {
      key: 'proposal:sidebar-follows-page-scope',
      id: null,
      repo: 'agent-harbor',
      specPath: 'specs/Task-Details-Review-Sidebar.md',
      title: 'The changes sidebar follows the page scope',
      text: 'The sidebar groups changes by active branch on the Manager conversation and by milestone on a branch session.',
      stage: 'proposed',
      stageSince: ago(30 * 60 * 1000, now),
      stuck: false,
      sessions: [],
      milestones: [],
      conversationId: 'conv-home',
    },
    {
      key: 'agent-harbor:FM-AREQ41',
      id: 'FM-AREQ41',
      repo: 'agent-harbor',
      specPath: 'specs/Manager-Agent.md',
      title: 'AREQs are found in every spec file of every workspace repository',
      text: 'The ledger reads committed AREQs, AREQs on a branch and proposals.',
      stage: 'approved',
      stageSince: ago(1 * DAY, now),
      stuck: false,
      initiative: 'Manager UX',
      milestones: [
        { file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org', id: 'FM15' },
      ],
      sessions: ['ux-ledger'],
      conversationId: 'conv-ledger',
    },
    {
      key: 'agent-harbor:FM-AREQ44',
      id: 'FM-AREQ44',
      repo: 'agent-harbor',
      specPath: 'specs/Manager-Agent.md',
      title: 'The undelivered inventory',
      text: 'Every approved AREQ not yet shipped is in the inventory, grouped by stage and initiative.',
      stage: 'planned',
      stageSince: ago(4 * DAY, now),
      stuck: true,
      initiative: 'Manager UX',
      milestones: [
        { file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org', id: 'FM16' },
      ],
      sessions: ['ux-changes', 'ux-ledger'],
    },
    {
      key: 'agent-harbor:RS-AREQ7',
      id: 'RS-AREQ7',
      repo: 'agent-harbor',
      specPath: 'specs/Task-Details-Review-Sidebar.md',
      title: 'The TUI prints the same record',
      text: 'The TUI changes pane prints the same review record.',
      stage: 'implemented',
      stageSince: ago(5 * 3600 * 1000, now),
      stuck: false,
      initiative: 'Review Sidebar',
      milestones: [{ file: 'milestones/Task-Details-Review-Sidebar.milestones.org', id: 'RS4' }],
      sessions: [],
    },
    {
      key: 'agent-harbor:WHOME-AREQ1',
      id: 'WHOME-AREQ1',
      repo: 'agent-harbor',
      specPath: 'specs/WebUI-PRD.md',
      title: 'The home page is a conversation with the Manager',
      text: 'The default route is the chat-centric home page.',
      stage: 'planned',
      stageSince: ago(DAY, now),
      stuck: false,
      initiative: 'Manager UX',
      milestones: [
        { file: 'milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org', id: 'FM18' },
      ],
      sessions: ['ux-home'],
    },
    {
      key: 'agent-harbor:FM-AREQ10',
      id: 'FM-AREQ10',
      repo: 'agent-harbor',
      specPath: 'specs/Manager-Agent.md',
      title: 'A shipped requirement',
      text: 'Already in a release; never shown as undelivered.',
      stage: 'shipped',
      stageSince: ago(20 * DAY, now),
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
      sessionAlias: 'ux-changes',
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
      byMilestone: [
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
      byCommit: [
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
      sessionAlias: 'ux-home',
      stage: 'waiting_for_review',
      record: record({
        areq_changes: [{ id: 'WHOME-AREQ1', path: 'specs/WebUI-PRD.md', change: 'modified' }],
        spec_files: [file('specs/WebUI-PRD.md', 'spec')],
        test_files: [file('webui/e2e-tests/tests/home-conversation.spec.ts', 'test', 'added')],
        implementation_files: [
          file('webui/app/src/routes/(app)/home.tsx', 'implementation', 'added'),
        ],
      }),
      byMilestone: [],
      byCommit: [],
    },
    {
      repo: 'agent-harbor',
      branch: 'ux-ledger',
      sessionAlias: 'ux-ledger',
      stage: 'landing',
      record: record({
        areq_changes: [{ id: 'FM-AREQ41', path: 'specs/Manager-Agent.md', change: 'modified' }],
        implementation_files: [file('crates/ah-areq-ledger/src/lib.rs', 'implementation', 'added')],
        test_files: [
          file('crates/ah-areq-ledger/tests/rebuild_equals_incremental.rs', 'test', 'added'),
        ],
      }),
      byMilestone: [],
      byCommit: [],
    },
  ];

  const needsYou: NeedsYouItem[] = [
    {
      id: 'fb-1',
      kind: 'feedback',
      sessionId: 'ux-ledger',
      sessionAlias: 'ux-ledger',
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
  let revision = 1;
  const delay = <T>(value: T): Promise<T> =>
    options?.latencyMs
      ? new Promise(resolve => setTimeout(() => resolve(value), options.latencyMs))
      : Promise.resolve(value);

  const find = (key: string): Areq => {
    const found = state.areqs.find(a => a.key === key);
    if (!found) throw new Error(`unknown AREQ ${key}`);
    return found;
  };
  const requireProposed = (areq: Areq): Areq => {
    if (areq.stage !== 'proposed') throw new Error(`AREQ ${areq.key} is not proposed`);
    return areq;
  };

  return {
    state,
    listAreqs: () =>
      delay({
        revision: `mock-${revision}`,
        items: structuredClone(state.areqs),
      }),
    approveAreq: (key, reworded) => {
      const areq = requireProposed(find(key));
      if (reworded?.title) areq.title = reworded.title;
      if (reworded?.text) areq.text = reworded.text;
      areq.stage = 'approved';
      areq.stageSince = new Date().toISOString();
      areq.approval = {
        at: areq.stageSince,
        landing: {
          state: 'queued',
          repo: areq.repo,
          branch: 'areq/approve-' + key.replace(/[^a-z0-9]+/gi, '-').toLowerCase(),
          via: 'land_queue',
        },
      };
      revision += 1;
      return delay(structuredClone(areq));
    },
    rejectAreq: (key, reason) => {
      const areq = requireProposed(find(key));
      areq.stage = 'rejected';
      areq.stageSince = new Date().toISOString();
      areq.rejection = { at: areq.stageSince, ...(reason ? { reason } : {}) };
      revision += 1;
      return delay(structuredClone(areq));
    },
    rewordAreq: (key, patch) => {
      const areq = requireProposed(find(key));
      if (patch.title !== undefined) areq.title = patch.title;
      if (patch.text !== undefined) areq.text = patch.text;
      revision += 1;
      return delay(structuredClone(areq));
    },
    // The mock does not model per-conversation branches: the filter is accepted and ignored.
    managerChanges: () => delay(structuredClone(state.branches)),
    sessionChanges: sessionId => {
      const found =
        state.branches.find(b => b.sessionId === sessionId || b.sessionAlias === sessionId) ??
        state.branches[0];
      if (!found) return Promise.reject(new Error(`no branch for ${sessionId}`));
      return delay(structuredClone(found));
    },
    needsYou: (_scope: ChangesScope) => delay(structuredClone(state.needsYou)),
  };
}
