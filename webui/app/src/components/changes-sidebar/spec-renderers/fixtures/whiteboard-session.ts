/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A research session that produced a feature catalog (the stand-in of the
 * Specs tab's renderers, specs/Specialized-Spec-Renderers.md SSR-AREQ8): the
 * catalog `specs/Whiteboard/features/` in the real file format
 * (ah-lib/specs/Feature-Catalog.md), its `Feature-Index.org`, a milestones
 * file (ah-lib/specs/Milestones-Files.md) and a Markdown overview — each as
 * it was before the session and after it. The record's patches are computed
 * from the two, so the Diff view, the field-level changes and the reversed
 * patch all agree.
 */

import { structuredPatch } from 'diff';

export interface FeatureSpec {
  id: string;
  title: string;
  status: 'proposed' | 'approved' | 'in_progress' | 'completed' | 'deferred';
  origin: 'developer' | 'agent';
  priority: string;
  complexity: 'trivial' | 'low' | 'medium' | 'high' | 'very_high';
  dependsOn: string[];
  milestone?: string;
  effort?: string;
  reportedBy?: string[];
  description: string;
  criteria: string[];
  technical?: string;
  related?: string[];
  notes?: string[];
}

/** One feature file, exactly as `ah research` writes it. */
export function featureOrg(f: FeatureSpec): string {
  const props = [
    `  :status: ${f.status}`,
    `  :origin: ${f.origin}`,
    `  :priority: ${f.priority}`,
    `  :complexity: ${f.complexity}`,
    `  :depends_on: ${f.dependsOn.join(' ')}`,
    ...(f.milestone ? [`  :milestone: ${f.milestone}`] : []),
    ...(f.effort ? [`  :estimated_effort: ${f.effort}`] : []),
    ...(f.reportedBy ? [`  :reported_by: ${f.reportedBy.join(' ')}`] : []),
  ];
  const lines = [
    `#+TITLE: ${f.title}`,
    '',
    '* Feature',
    '  :PROPERTIES:',
    ...props,
    '  :END:',
    '',
    ...wrap(f.description),
    '',
    '* Acceptance Criteria',
    '',
    ...f.criteria.map(c => `- [ ] ${c}`),
  ];
  if (f.technical) lines.push('', '* Technical Description', '', f.technical.trim());
  if (f.related) lines.push('', '* Related Specs', '', ...f.related.map(r => `- ${r}`));
  if (f.notes) lines.push('', '* Notes', '', ...f.notes.map(n => `- ${n}`));
  return `${lines.join('\n')}\n`;
}

/** Hard-wrapped at 80 columns, as the agents write prose. */
function wrap(text: string): string[] {
  const out: string[] = [];
  let line = '';
  for (const word of text.split(/\s+/)) {
    if (line && line.length + word.length + 1 > 80) {
      out.push(line);
      line = word;
    } else line = line ? `${line} ${word}` : word;
  }
  if (line) out.push(line);
  return out;
}

export const CATALOG_DIR = 'specs/Whiteboard/features';
export const MILESTONES_PATH = 'milestones/Whiteboard.milestones.org';
export const OVERVIEW_PATH = 'specs/Whiteboard/Overview.md';

const AUTH: FeatureSpec = {
  id: 'user-authentication',
  title: 'User Authentication',
  status: 'approved',
  origin: 'developer',
  priority: 'P1',
  complexity: 'medium',
  dependsOn: [],
  milestone: 'M1',
  effort: '1 week',
  reportedBy: ['claude', 'codex', 'gemini'],
  description:
    'Sign up and sign in with email and password or an OAuth provider, so every board, edit and comment is attributed to a person.',
  criteria: [
    'A visitor signs up with email and password and receives a verification email',
    'A user signs in with GitHub or Google OAuth without creating a password',
    'A password reset link expires after 30 minutes and works once',
    'Sessions expire after 14 days of inactivity',
    'Every API request without a valid session answers 401',
  ],
  related: ['[[file:../../Auth.md][Auth]] -- session and token model'],
};

const PROJECTS: FeatureSpec = {
  id: 'workspace-projects',
  title: 'Workspaces and Projects',
  status: 'approved',
  origin: 'developer',
  priority: 'P2',
  complexity: 'low',
  dependsOn: ['user-authentication'],
  milestone: 'M1',
  description:
    'Boards live in projects inside a team workspace; members are invited by email and get viewer, editor or owner rights.',
  criteria: [
    'An owner creates a workspace and invites members by email',
    'A project lists its boards with their last-edited time and editor',
    'A viewer can open a board but cannot change it',
    'Removing a member revokes their access within one minute',
    'A board can be moved between projects of the same workspace',
  ],
};

const CANVAS: FeatureSpec = {
  id: 'canvas-engine',
  title: 'Canvas Rendering Engine',
  status: 'in_progress',
  origin: 'agent',
  priority: 'P1',
  complexity: 'very_high',
  dependsOn: [],
  milestone: 'M1',
  effort: '3 weeks',
  reportedBy: ['claude', 'codex', 'gemini', 'grok'],
  description:
    'An infinite canvas with pan and zoom that renders thousands of objects at 60 fps on a mid-range laptop, the base of every drawing tool.',
  criteria: [
    'Pan and zoom stay at 60 fps with 5000 objects on screen',
    'Zoom ranges from 2% to 6400% and keeps the point under the cursor fixed',
    'Only objects in the viewport are drawn (culling)',
    'Text stays sharp at every zoom level',
    'A board of 20 000 objects opens in under two seconds',
  ],
  technical: `The renderer draws to a WebGL2 canvas through a retained scene graph. Each
object owns a GPU buffer slice; a frame redraws only the tiles whose objects
changed.

** Trade-offs

- /WebGL2 vs Canvas 2D/: Canvas 2D is simpler but falls below 30 fps past
  2000 paths in our benchmark.
- /Tiles/: 512 px tiles keep the redraw cost proportional to the change.`,
};

const SHAPES: FeatureSpec = {
  id: 'shape-tools',
  title: 'Shape Tools',
  status: 'proposed',
  origin: 'agent',
  priority: 'P3',
  complexity: 'high',
  dependsOn: ['canvas-engine'],
  milestone: 'M2',
  description: 'Rectangles, ellipses, lines, arrows and sticky notes, drawn with one drag each.',
  criteria: [
    'Each shape is drawn with a single drag and snaps to the grid when Shift is held',
    'Arrows stay attached to the shapes they connect when those move',
    'Sticky notes grow with their text',
    'Fill, stroke and opacity are editable from the toolbar',
    'Every shape tool has a one-key shortcut',
  ],
};

const TEXT: FeatureSpec = {
  id: 'text-editing',
  title: 'Text Editing',
  status: 'proposed',
  origin: 'agent',
  priority: 'P3',
  complexity: 'high',
  dependsOn: ['canvas-engine'],
  milestone: 'M2',
  description: 'Rich text boxes on the canvas: fonts, sizes, bold, italic, lists and links.',
  criteria: [
    'Text boxes support bold, italic, underline, lists and links',
    'Pasting rich text keeps its formatting',
    'Text wraps inside a fixed-width box and grows in an auto-width one',
    'Spell checking uses the browser dictionary',
    'Editing a text box never moves the canvas',
  ],
};

const SELECTION: FeatureSpec = {
  id: 'selection-transform',
  title: 'Selection and Transform',
  status: 'proposed',
  origin: 'agent',
  priority: 'P4',
  complexity: 'high',
  dependsOn: ['canvas-engine', 'shape-tools'],
  milestone: 'M2',
  description: 'Select one or many objects, then move, resize, rotate, align and group them.',
  criteria: [
    'Marquee and Shift-click select several objects',
    'Resizing keeps the aspect ratio when Shift is held',
    'Align and distribute act on the selection',
    'Grouped objects move and resize together',
    'Undo restores a transform in one step',
  ],
};

const WEBSOCKET: FeatureSpec = {
  id: 'websocket-infrastructure',
  title: 'WebSocket Infrastructure',
  status: 'proposed',
  origin: 'agent',
  priority: 'P3',
  complexity: 'medium',
  dependsOn: ['user-authentication'],
  milestone: 'M2',
  description:
    'Authenticated, resumable WebSocket connections fanned out across stateless servers through Redis pub/sub.',
  criteria: [
    'A client reconnects after a network drop and resumes without reloading',
    'A message reaches every client of a board within 100 ms at p95',
    'Connections authenticate with the session, never a query-string token',
    'A server can be drained without dropping messages',
    'The connection count per server is exported as a metric',
  ],
};

const COLLAB_BEFORE: FeatureSpec = {
  id: 'real-time-collaboration',
  title: 'Real-Time Collaboration',
  status: 'proposed',
  origin: 'developer',
  priority: 'P5',
  complexity: 'very_high',
  dependsOn: ['user-authentication', 'canvas-engine'],
  milestone: 'M3',
  effort: '3-4 weeks',
  reportedBy: ['claude', 'codex', 'gemini', 'grok'],
  description:
    'Several people edit the same board at once with live cursors and presence; concurrent edits merge without conflicts or lost work.',
  criteria: [
    'Two users see each other’s edits within 200 ms',
    'Remote cursors and selections show in each collaborator’s colour',
    'Offline edits merge on reconnect without data loss',
    'Undo affects only the local user’s changes',
    'Concurrent edits to one object produce a deterministic result',
  ],
  technical: `The collaboration engine uses a Yjs-compatible CRDT. Each board is one Y.Doc:

- =Y.Map= per object, keyed by object id
- the awareness protocol for cursors and presence

** Trade-offs

- /Yjs vs Automerge/: Yjs has the smaller wire format; Automerge has richer
  merge semantics but 2-3x larger sync messages.`,
  related: ['[[file:../../Collaboration-Engine.md][Collaboration Engine]] -- CRDT details'],
  notes: ['Mobile clients may need a simplified presence model to save bandwidth.'],
};

const COLLAB_AFTER: FeatureSpec = {
  ...COLLAB_BEFORE,
  priority: 'P2',
  dependsOn: ['user-authentication', 'canvas-engine', 'websocket-infrastructure'],
  criteria: [
    ...COLLAB_BEFORE.criteria,
    'Presence shows who is online, idle or away, updated within five seconds',
    'Ten simultaneous editors on one board cause no visible lag',
  ],
};

const EXPORT_BEFORE: FeatureSpec = {
  id: 'export-formats',
  title: 'Export Formats',
  status: 'proposed',
  origin: 'agent',
  priority: 'P3',
  complexity: 'medium',
  dependsOn: ['canvas-engine'],
  milestone: 'M4',
  description: 'Export a board or a selection as PNG, SVG or PDF.',
  criteria: [
    'PNG export offers 1x, 2x and 4x scale',
    'SVG export keeps text as text',
    'PDF export paginates a large board',
    'Exporting a selection exports only it',
    'Exports of a 5000-object board finish within ten seconds',
  ],
};

const EXPORT_AFTER: FeatureSpec = { ...EXPORT_BEFORE, priority: 'P7' };

const COMMENTS: FeatureSpec = {
  id: 'comments-and-mentions',
  title: 'Comments and Mentions',
  status: 'proposed',
  origin: 'agent',
  priority: 'P3',
  complexity: 'medium',
  dependsOn: ['real-time-collaboration', 'user-authentication'],
  milestone: 'M3',
  reportedBy: ['claude', 'gemini'],
  description:
    'Pin a comment thread to a point of the board, mention a member with @, and resolve the thread when done.',
  criteria: [
    'A comment pins to a canvas point and moves with the object under it',
    'Typing @ suggests workspace members and notifies the mentioned one',
    'Resolving a thread hides it and keeps it in the history',
    'Comment threads update live for every viewer',
    'A viewer can comment but cannot edit the board',
  ],
};

const VERSIONS: FeatureSpec = {
  id: 'version-history',
  title: 'Version History',
  status: 'proposed',
  origin: 'agent',
  priority: 'P5',
  complexity: 'high',
  dependsOn: ['real-time-collaboration'],
  milestone: 'M2',
  reportedBy: ['codex'],
  description:
    'Browse a board’s past versions by time and author, compare one with now, and restore it as a new version.',
  criteria: [
    'Versions are kept every ten minutes of editing and on every share',
    'Each version names its authors',
    'Restoring a version creates a new version, never rewrites history',
    'Comparing two versions highlights the changed objects',
    'History older than 90 days is thinned to one version a day',
  ],
};

const OFFLINE: FeatureSpec = {
  id: 'offline-mode',
  title: 'Offline Mode',
  status: 'proposed',
  origin: 'agent',
  priority: 'P7',
  complexity: 'high',
  dependsOn: ['real-time-collaboration'],
  reportedBy: ['gemini'],
  description:
    'Keep editing a recently opened board without a connection; changes sync on reconnect.',
  criteria: [
    'The last ten opened boards are available offline',
    'Edits made offline sync within five seconds of reconnecting',
    'The UI says when the board is offline',
    'Conflicting offline edits merge as live edits do',
    'Offline storage stays under 200 MB',
  ],
};

const TEMPLATES: FeatureSpec = {
  id: 'templates-gallery',
  title: 'Templates Gallery',
  status: 'proposed',
  origin: 'agent',
  priority: 'P8',
  complexity: 'low',
  dependsOn: ['workspace-projects'],
  description: 'Start a board from a template: retrospectives, flowcharts, kanban.',
  criteria: [
    'The gallery lists at least twelve templates by category',
    'A template opens as a new board in the current project',
    'A workspace can publish its own templates',
    'Templates have previews',
    'Search finds templates by name',
  ],
};

const PLUGINS: FeatureSpec = {
  id: 'plugin-api',
  title: 'Plugin API',
  status: 'deferred',
  origin: 'agent',
  priority: 'P10',
  complexity: 'very_high',
  dependsOn: ['canvas-engine', 'selection-transform'],
  description: 'Third-party plugins that add tools and panels through a sandboxed API.',
  criteria: [
    'A plugin runs in a sandboxed iframe with no access to the session',
    'Plugins can add a toolbar tool and a side panel',
    'A plugin reads and writes the selection through the API only',
    'Installing a plugin asks for its declared permissions',
    'A crashing plugin never takes the board down',
  ],
};

export const BEFORE_FEATURES: FeatureSpec[] = [
  AUTH,
  PROJECTS,
  CANVAS,
  SHAPES,
  TEXT,
  SELECTION,
  WEBSOCKET,
  COLLAB_BEFORE,
  EXPORT_BEFORE,
  TEMPLATES,
  PLUGINS,
];

export const AFTER_FEATURES: FeatureSpec[] = [
  AUTH,
  PROJECTS,
  CANVAS,
  SHAPES,
  TEXT,
  SELECTION,
  WEBSOCKET,
  COLLAB_AFTER,
  EXPORT_AFTER,
  COMMENTS,
  VERSIONS,
  OFFLINE,
  PLUGINS,
];

/** `Feature-Index.org` as `ah feature-catalog rebuild-index` writes it. */
export function featureIndexOrg(features: FeatureSpec[], providers: string): string {
  const rows = features.map(
    f =>
      `| [[file:${f.id}.org][${f.id}]] | ${f.status} | ${f.priority} | ${f.complexity} | ${f.dependsOn.join(' ')} |`,
  );
  const count = (s: FeatureSpec['status']) => features.filter(f => f.status === s).length;
  return `#+TITLE: Whiteboard Feature Index

* Features

| Feature | Status | Priority | Complexity | Depends on |
|---------+--------+----------+------------+------------|
${rows.join('\n')}

* Statistics

- Total: ${features.length}
- Proposed: ${count('proposed')}, approved: ${count('approved')}, in progress: ${count('in_progress')}, deferred: ${count('deferred')}

* Discovery Sweep

${providers}
`;
}

const MILESTONES_BEFORE = `#+TITLE: Whiteboard Milestones

* Document
  :PROPERTIES:
  :next_steps: Finish the canvas engine benchmark, then start the shape tools
  :last_updated: 2026-11-20
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: A collaborative whiteboard for small teams
  :related_specs: specs/Whiteboard/features/
  :END:

  The first release: boards, drawing tools and live collaboration.

* Milestones

** M1: Accounts and the canvas
   :PROPERTIES:
   :status: in_progress
   :depends_on:
   :END:

*** Deliverables
    - [x] Email and OAuth sign-in
    - [x] Workspaces, projects and invitations
    - [ ] The WebGL canvas with pan and zoom

*** Verification
    - test_name: wb_m1_signin_roundtrip
      description: Sign up, verify, sign in, sign out
      status: passing

** M2: Drawing tools
   :PROPERTIES:
   :status: planned
   :depends_on: M1
   :END:

*** Deliverables
    - [ ] Shape tools
    - [ ] Text editing
    - [ ] Selection and transform

*** Verification
    - test_name: wb_m2_shapes_snap
      description: Shapes snap to the grid with Shift
      status: pending

** M3: Live collaboration
   :PROPERTIES:
   :status: planned
   :depends_on: M2
   :END:

*** Deliverables
    - [ ] CRDT document model
    - [ ] Cursors and presence

*** Verification
    - test_name: wb_m3_two_editors
      description: Two editors converge
      status: pending
`;

const MILESTONES_AFTER = MILESTONES_BEFORE.replace(
  ':next_steps: Finish the canvas engine benchmark, then start the shape tools',
  ':next_steps: Start the shape tools; the WebSocket layer moves into M2',
)
  .replace(
    `** M1: Accounts and the canvas
   :PROPERTIES:
   :status: in_progress`,
    `** M1: Accounts and the canvas
   :PROPERTIES:
   :status: completed`,
  )
  .replace(
    '    - [ ] The WebGL canvas with pan and zoom',
    '    - [x] The WebGL canvas with pan and zoom',
  )
  .replace(
    `    - [ ] Selection and transform
`,
    `    - [ ] Selection and transform
    - [ ] Authenticated WebSocket connections
`,
  )
  .replace(':current_milestone: M1', ':current_milestone: M2').concat(`
** M4: Export and history
   :PROPERTIES:
   :status: planned
   :depends_on: M3
   :END:

*** Deliverables
    - [ ] PNG, SVG and PDF export
    - [ ] Version history

*** Verification
    - test_name: wb_m4_export_svg_text
      description: SVG export keeps text as text
      status: pending
`);

const OVERVIEW = `# Whiteboard

A collaborative whiteboard for small teams: boards in projects, drawing
tools, and live collaboration with cursors and comments.

## Scope of the first release

- Accounts, workspaces and projects
- The canvas and its drawing tools
- Live collaboration, comments and version history

The feature catalog under \`features/\` is the inventory; the milestones
file orders it.
`;

export interface SessionFile {
  path: string;
  before?: string;
  after?: string;
}

const featurePath = (id: string) => `${CATALOG_DIR}/${id}.org`;

/** Every file of the workspace the fixture knows, before and after the session. */
export function whiteboardFiles(): SessionFile[] {
  const files = new Map<string, SessionFile>();
  for (const f of BEFORE_FEATURES)
    files.set(featurePath(f.id), { path: featurePath(f.id), before: featureOrg(f) });
  for (const f of AFTER_FEATURES) {
    const path = featurePath(f.id);
    files.set(path, { ...(files.get(path) ?? { path }), after: featureOrg(f) });
  }
  files.set(`${CATALOG_DIR}/Feature-Index.org`, {
    path: `${CATALOG_DIR}/Feature-Index.org`,
    before: featureIndexOrg(
      BEFORE_FEATURES,
      'Four providers asked; all four answered. No contradictions: checked and found none.',
    ),
    after: featureIndexOrg(
      AFTER_FEATURES,
      'Four providers asked; three answered (grok timed out after 600 s).\n\n- real-time-collaboration :priority: — P2 (claude, codex), P5 (gemini). Carried: P2 (majority).',
    ),
  });
  files.set(MILESTONES_PATH, {
    path: MILESTONES_PATH,
    before: MILESTONES_BEFORE,
    after: MILESTONES_AFTER,
  });
  files.set(OVERVIEW_PATH, { path: OVERVIEW_PATH, after: OVERVIEW });
  return [...files.values()];
}

/** A unified diff of `before` → `after` from the first hunk on (the record's `patch`). */
export function unifiedPatch(
  path: string,
  before: string | undefined,
  after: string | undefined,
): string {
  const p = structuredPatch(path, path, before ?? '', after ?? '', '', '', { context: 3 });
  return p.hunks
    .map(h => {
      const oldStart = h.oldLines === 0 ? 0 : h.oldStart;
      const newStart = h.newLines === 0 ? 0 : h.newStart;
      return [`@@ -${oldStart},${h.oldLines} +${newStart},${h.newLines} @@`, ...h.lines].join('\n');
    })
    .join('\n');
}

/** The changed files of the session as the review record lists them, with their patches. */
export function whiteboardChangedFiles(): {
  path: string;
  status: 'added' | 'modified' | 'deleted';
  patch: string;
}[] {
  return whiteboardFiles()
    .filter(f => f.before !== f.after)
    .map(f => ({
      path: f.path,
      status: f.before === undefined ? 'added' : f.after === undefined ? 'deleted' : 'modified',
      patch: unifiedPatch(f.path, f.before, f.after),
    }));
}

/** The workspace after the session, by path (what the session file route serves). */
export function whiteboardHeads(): Record<string, string> {
  return Object.fromEntries(
    whiteboardFiles()
      .filter(f => f.after !== undefined)
      .map(f => [f.path, f.after!]),
  );
}
