/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The design review groups of the WebUI visual design campaign: what one
 * reviewer sees side by side (specs/Design-System/WebUI/README.md → Review
 * group catalogue). `just webui-screenshot-stories --group <id>` captures a
 * group: its stories × sizes × themes.
 *
 * Editing: each group lists entries. An entry is
 *   - a story id (`'pages-home--conversation'`), or
 *   - `{ id, sizes?, themes?, waitFor? }` for one story with its own sizes,
 *     themes or a CSS selector to wait for before the screenshot, or
 *   - `{ title, ... }` for every story whose Storybook title is exactly
 *     `title`, or `{ titlePrefix, ... }` for every title starting with it
 *     (new stories under that title join the group by themselves).
 * Sizes: a story's own, else the group's, else all of DESIGN_SIZES; themes
 * likewise. `--sizes` / `--themes` on the command line override them all.
 * A story id missing from Storybook is reported and skipped, so a group may
 * name a story a brief asks for before it exists.
 *
 * The per-surface briefs (specs/Design-System/WebUI/*.md, section 9) are
 * the source of truth for what each group holds; keep this file in step.
 */

/** Sizes by width (height 1000), as the briefs name them. */
export const DESIGN_SIZES = ['900', '1280', '1600', '1920'] as const;
export const DESIGN_THEMES = ['dark', 'light'] as const;

export interface EntryOptions {
  sizes?: string[];
  themes?: string[];
  /** A CSS selector that must be visible before the screenshot (after the play function). */
  waitFor?: string;
}

export type GroupEntry =
  | string
  | ({ id: string } & EntryOptions)
  | ({ title: string } & EntryOptions)
  | ({ titlePrefix: string } & EntryOptions);

export interface ReviewGroup {
  description: string;
  sizes?: string[];
  themes?: string[];
  entries: GroupEntry[];
}

const ALL = [...DESIGN_SIZES];
const PAGE_SIZES = ['1280', '1600'];
const COMPONENT = ['1280'];

/** Every popup-open story: the `popups` group and the `states-*` groups that show their surface's popups. */
const TOP_BAR_POPUPS: GroupEntry[] = [
  // The bar on its own (top-bar.md section 9).
  'shell-top-bar--hamburger-open',
  { id: 'shell-top-bar--hamburger-open-narrow', sizes: ['mobile'] },
  'shell-top-bar--priority-menu-open',
  'shell-top-bar--workspace-switcher-open',
  'shell-top-bar--strip-popup-commit',
  'shell-top-bar--strip-popup-moment',
  'shell-top-bar--search-loading',
  'shell-top-bar--search-no-matches',
  'shell-top-bar--manager-popup-open',
  'shell-top-bar--status-bar-inbox-open-empty',
  'shell-top-bar--status-bar-inbox-loading',
  'shell-top-bar--status-bar-inbox-failed',
  'shell-top-bar--status-bar-inbox-degraded',
  'shell-top-bar--status-bar-budget-pause-open',
  'shell-top-bar--status-bar-focus',
  'pages-home--conversation-inbox-open',
  'pages-taskdetails--pie-popup-sessions',
  { id: 'components-workspaceswitcher--with-template-picker', sizes: COMPONENT },
  {
    id: 'components-taskdetails-openinidebutton--story-task-details-open-ide-local-and-remote',
    sizes: COMPONENT,
  },
  // The same popups in the page.
  'pages-taskdetails--pie-popup',
  'pages-taskdetails--pie-popup-clipboard-refuses',
  'pages-taskdetails--share-menu-open',
  'pages-taskdetails--open-in-ide-menu-open',
  'pages-taskdetails--priority-menu-open',
  'pages-taskdetails--workspace-switcher-open',
  'pages-taskdetails--hamburger-menu-open',
  'pages-taskdetails--session-navigator-open',
  'pages-taskdetails--timeline-marker-popup-open',
  'shell-top-bar--search-completions',
  'shell-top-bar--search-fails',
];

const INSTRUCTION_CARD_POPUPS: GroupEntry[] = [
  'pages-taskdetails--model-dialog',
  'pages-taskdetails--model-dialog-agent-switch',
  'pages-taskdetails--model-switch-fails',
  // The spend chip shows from ~1440 px wide (as cost-popup-open).
  { id: 'pages-taskdetails--multi-model-spend', sizes: ['1600', '1920'] },
  // The spend and context chips show from ~1440 px wide.
  { id: 'pages-taskdetails--cost-popup-open', sizes: ['1600', '1920'] },
  { id: 'pages-taskdetails--context-popup', sizes: ['1600', '1920'] },
  'pages-taskdetails--advanced-launch-open',
];

const SIDEBAR_POPUPS: GroupEntry[] = [
  { id: 'components-workspacesidebar--pie-popup-open', sizes: ['1600'] },
  { id: 'changes-sidebar--filter-key-menu-open', sizes: ['1600'] },
  'pages-taskdetails--changes-filter-help-open',
  'pages-taskdetails--changes-filter-options-open',
  'pages-taskdetails--history-search-options-open',
  { id: 'changes-files-panel--file-list-open', sizes: ['1600'] },
  { id: 'changes-files-panel--range-comment-open', sizes: ['1600'] },
  { id: 'changes-areq-card--range-comment-open', sizes: ['1600'] },
];

const FEEDBACK_POPUPS: GroupEntry[] = [
  'pages-taskdetails-questions--all-questions-open',
  'pages-taskdetails--feedback-custom-form',
  'pages-taskdetails--feedback-lightbox-open',
  'pages-taskdetails-questions--twelve-questions-seventh-open',
];

export const REVIEW_GROUPS: Record<string, ReviewGroup> = {
  shell: {
    description:
      'home vs task page vs conversation page vs dashboard vs workspace index: one top bar, status bar, sidebars',
    sizes: ALL,
    entries: [
      'pages-home--new-conversation',
      'pages-home--conversation',
      'pages-taskdetails--default',
      'pages-dashboard--default',
      'pages-home--left-sidebar-maximized',
      'pages-taskdetails--center-only',
      'pages-workspace-index--issues',
      'shell-top-bar--task-page',
      'shell-top-bar--conversation',
      'components-layout-navbar--default',
    ],
  },

  popups: {
    description:
      'every popup, menu, popover, modal and the lightbox: one elevation, border, radius',
    sizes: PAGE_SIZES,
    entries: [
      ...TOP_BAR_POPUPS,
      ...INSTRUCTION_CARD_POPUPS,
      ...SIDEBAR_POPUPS,
      ...FEEDBACK_POPUPS,
      'pages-taskdetails--inbox-list-open',
      'shell-top-bar--status-bar-inbox-open',
      'shell-top-bar--status-bar-all-shortcuts-open',
      { id: 'components-layout-executorsummary--multi-os-open', sizes: COMPONENT },
      { id: 'components-layout-executorsummary--all-unavailable-open', sizes: COMPONENT },
      'pages-portal--api-keys-create-modal-open',
      'pages-portal--api-keys-key-created',
      'pages-portal--api-keys-revoke-modal-open',
      'pages-taskdetails--row-menu-open',
      { id: 'common-modelsdropdown--default', sizes: COMPONENT },
      { id: 'common-modelsdropdown--arena-mode', sizes: COMPONENT },
      { id: 'components-workspacetemplatepicker--default', sizes: COMPONENT },
      'pages-home--advanced-launch-open',
      { id: 'components-workspaceswitcher--dropdown-open', sizes: COMPONENT },
      { id: 'components-workspaceswitcher--with-index-counters', sizes: COMPONENT },
      { id: 'task-feed-launchoptionsmodal--with-extras', sizes: COMPONENT },
      { id: 'task-details-sessionbreadcrumbs--dropdown-open', sizes: COMPONENT },
      { id: 'task-details-outputinspectionmodal--build-failure', sizes: COMPONENT },
      { id: 'common-tooltip--on-icon-button', sizes: COMPONENT },
    ],
  },

  sidebars: {
    description:
      'left and right sidebars: tab/header heights, filter boxes aligned, row rhythm, card grid',
    entries: [
      { id: 'pages-taskdetails--default', sizes: ALL },
      { id: 'pages-taskdetails--left-wide', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--review-areqs', sizes: ALL },
      { id: 'pages-taskdetails--review-code', sizes: ALL },
      { id: 'pages-home--with-changes-sidebar', sizes: ALL },
      { id: 'pages-home--left-sidebar-maximized', sizes: ALL },
      { id: 'pages-home--changes-sidebar-maximized', sizes: ['1600'] },
      { id: 'pages-home--many-branches', sizes: ['1600'] },
      { id: 'components-workspacesidebar--width-320', sizes: ['1600'] },
      { id: 'components-workspacesidebar--width-640', sizes: ['1600'] },
      { id: 'components-workspacesidebar--width-960', sizes: ['1600'] },
      { id: 'components-workspacesidebar--width-1280', sizes: ['1920'] },
      { id: 'components-workspacesidebar--full-screen', sizes: ['1600', '1920'] },
      { id: 'components-workspacesidebar--in-page', sizes: ['1600', '1920'] },
      { id: 'changes-sidebar--manager-medium', sizes: ['1600'] },
      { id: 'changes-sidebar--branch-code-medium', sizes: ['1600'] },
    ],
  },

  feed: {
    description: 'the central feed on the reference recordings, every row kind and verbosity',
    entries: [
      { id: 'pages-taskdetails--recorded-claude-code-gui', sizes: ALL },
      { id: 'pages-taskdetails--recorded-codex-gui', sizes: ALL },
      { id: 'pages-taskdetails--recorded-feed-coverage-gui', sizes: ALL },
      { id: 'pages-taskdetails--recorded-feed-runs-gui', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--streaming-feed', sizes: ['1600'] },
      { title: 'Components/TaskDetails/ActivityFeed', sizes: ['1280'] },
    ],
  },

  'activity-feed-gui': {
    // activity-feed-gui.md: the activity feed in each GUI style over every
    // scenario (the recordings and the synthetic multi-author session), the
    // spacing settings and the 2,000-call session.
    description: 'the activity feed in each GUI style on the same recordings',
    sizes: PAGE_SIZES,
    entries: [{ title: 'Components/TaskDetails/ActivityFeed' }],
  },

  'instruction-card': {
    description: 'the card in GUI/TUI/LLM, indicator popups, composer states',
    entries: [
      { id: 'pages-taskdetails--default', sizes: ALL },
      { id: 'pages-taskdetails--terminal-view', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--recorded-codex-raw-llm', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--model-not-listed', sizes: PAGE_SIZES },
      ...INSTRUCTION_CARD_POPUPS,
      { id: 'pages-home--new-conversation', sizes: PAGE_SIZES },
      { title: 'Task Details/InstructionsCard', sizes: COMPONENT },
    ],
  },

  'center-views': {
    description: 'the TUI and LLM views',
    entries: [
      { id: 'pages-taskdetails--terminal-view', sizes: ALL },
      { id: 'pages-taskdetails--recorded-codex-tui', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--recorded-claude-code-tui', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--recorded-feed-coverage-tui', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--recorded-codex-raw-llm', sizes: ALL },
      { id: 'pages-taskdetails--recorded-claude-code-raw-llm', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--recorded-feed-coverage-raw-llm', sizes: PAGE_SIZES },
      { title: 'Components/LlmTraffic/RawLlmView', sizes: ['1280'] },
    ],
  },

  // specs/Design-System/WebUI/feedback.md section 9.
  feedback: {
    description: 'feedback rows, forms, the Questions page, the lightbox',
    entries: [
      { id: 'pages-taskdetails--default', sizes: ['900', '1280', '1920'] },
      { id: 'pages-taskdetails-questions--twelve-questions', sizes: ['900', '1600'] },
      {
        id: 'pages-taskdetails-questions--twelve-questions-seventh-open',
        sizes: ['900', '1280', '1600'],
      },
      { id: 'pages-taskdetails-questions--question-plot-form', sizes: ['1280', '1600', '1920'] },
      { id: 'pages-taskdetails-questions--question-layout-variants', sizes: ['1280', '1920'] },
      { id: 'pages-taskdetails-questions--question-migration-confirmation', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails-questions--question-video-notice', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--feedback-custom-form', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--feedback-mockups', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--feedback-lightbox-open', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--feedback-screenshots', sizes: PAGE_SIZES },
      { id: 'pages-taskdetails--feedback-answer-fails', sizes: ['900', '1600'] },
      { id: 'pages-home--conversation-started-by-an-event', sizes: ['1600'] },
      { title: 'Components/TaskDetails/FeedbackResponse', sizes: COMPONENT },
      { title: 'Components/FeedbackBadge', sizes: COMPONENT },
    ],
  },

  components: {
    description:
      'one component across its contexts: pie rings, avatars, buttons, icon buttons, inputs',
    sizes: COMPONENT,
    entries: [
      // Pie rings: the sidebar, the top bar, the context indicator.
      { title: 'Components/TaskDetails/ProgressDot' },
      'shell-top-bar--task-page',
      'components-workspacesidebar--default',
      // Avatars and model marks.
      'shell-top-bar--task-page-six-agents',
      'task-details-sessionbreadcrumbs--with-active-agents',
      // A conversation's turns are the activity feed's rows (its bubbles and marks).
      'pages-home--conversation',
      // Buttons, icon buttons and inputs.
      'task-details-instructionscard--full-featured-session',
      'shell-top-bar--status-bar-row',
      'changes-sidebar--manager-filter-shortcuts',
      { title: 'Common/Tooltip' },
      { title: 'Components/Icon' },
      // Cards across contexts (dashboard.md section 9).
      { title: 'Components/SessionCard' },
      'task-feed-taskcard--compact-running',
    ],
  },

  themes: {
    description: 'the same stories in dark and light',
    sizes: ['1600'],
    themes: [...DESIGN_THEMES],
    entries: [
      'pages-home--conversation',
      'pages-taskdetails--default',
      'pages-taskdetails--recorded-claude-code-gui',
      'pages-taskdetails--review-code',
      'pages-taskdetails--share-menu-open',
      'pages-taskdetails--feedback-custom-form',
      'pages-dashboard--default',
      'pages-workspace-index--issues',
      'pages-settings--default',
      'pages-auth-deviceverification--default',
    ],
  },

  'secondary-pages': {
    description:
      'Settings, account limits, auth, arena, leaderboard, portal, admin: one family of pages',
    sizes: PAGE_SIZES,
    entries: [
      { title: 'Pages/Settings' },
      { titlePrefix: 'Pages/Auth/' },
      { title: 'Pages/Sign In' },
      { title: 'Pages/Arena' },
      { title: 'Pages/Leaderboard' },
      // The admin and tenant portal pages.
      { title: 'Pages/Admin' },
      { title: 'Pages/Portal' },
      { title: 'Admin/FleetDashboard' },
      { title: 'Pages/Org Chart' },
    ],
  },

  // The installed app on a phone (WebUI-PRD.md WUI-PHONE-AREQ1): each page at
  // its phone's own size, its safe areas shown (src/stories/phone-frame.tsx).
  phone: {
    description:
      'home, task details, notes and settings on an iPhone 13 and a Pixel 7, and a live call under the keyboard on a 360 px phone: touch targets, safe areas, no sideways scroll',
    entries: [
      { id: 'pages-home--new-conversation-i-phone', sizes: ['mobile'] },
      { id: 'pages-home--new-conversation-pixel', sizes: ['pixel'] },
      { id: 'pages-taskdetails--default-i-phone', sizes: ['mobile'] },
      { id: 'pages-taskdetails--default-pixel', sizes: ['pixel'] },
      { id: 'pages-notes--new-note-i-phone', sizes: ['mobile'] },
      { id: 'pages-notes--new-note-pixel', sizes: ['pixel'] },
      { id: 'pages-notes--list-pixel', sizes: ['pixel'] },
      { id: 'pages-settings--notifications-i-phone', sizes: ['mobile'] },
      { id: 'pages-settings--general-pixel', sizes: ['pixel'] },
      // A live call with the on-screen keyboard up (WCALL-AREQ4).
      { id: 'pages-taskdetails--phone-keyboard-live-call', sizes: ['phone360'] },
    ],
  },

  // M3: one representative story per surface, all at 1600.
  'cross-screen': {
    description: 'all surfaces at 1600 px, dark and light (one representative story each)',
    sizes: ['1600'],
    entries: [
      'pages-home--conversation', // home
      'pages-taskdetails--default', // task details
      'shell-top-bar--task-page', // top bar
      'components-workspacesidebar--in-page', // left sidebar
      'pages-taskdetails--review-areqs', // right sidebar
      'pages-taskdetails--recorded-claude-code-gui', // feed
      'task-details-instructionscard--full-featured-session', // instruction card
      'pages-taskdetails--recorded-codex-raw-llm', // center views
      'shell-top-bar--status-bar-row', // status bar
      'pages-taskdetails--feedback-custom-form', // feedback
      'pages-dashboard--default', // dashboard
      'pages-workspace-index--areqs-grid', // workspace index
      'pages-taskdetails--share-menu-open', // popups
      'pages-home--advanced-launch-open', // modals
      'pages-settings--default', // settings
      'pages-auth-deviceverification--default', // auth
      'pages-arena--battle-complete', // arena
      'pages-leaderboard--coding-leaderboard', // leaderboard
      'pages-portal--api-keys', // portal
    ],
  },

  // Every state of one surface.
  'states-top-bar': {
    description: 'the top bar: agent counts, narrow, search, every popup',
    sizes: PAGE_SIZES,
    entries: [
      { title: 'Shell/Top bar', sizes: COMPONENT },
      'pages-taskdetails--one-agent',
      'pages-taskdetails--three-agents',
      'pages-taskdetails--six-agents',
      { id: 'pages-taskdetails--narrow', sizes: ['900'] },
      { id: 'components-layout-navbar--narrow-viewport', sizes: ['900'] },
      { title: 'Components/TaskDetails/ActivityStrip', sizes: COMPONENT },
      { title: 'Components/TaskDetails/TimelineScrub', sizes: COMPONENT },
      ...TOP_BAR_POPUPS,
    ],
  },

  'states-left-sidebar': {
    description: 'the tree sidebar: collapsed, wide, many branches, empty, history, card grid',
    sizes: PAGE_SIZES,
    entries: [
      'pages-taskdetails--left-collapsed',
      'pages-taskdetails--left-wide',
      'pages-taskdetails--history-search-options-open',
      'pages-home--many-branches',
      'pages-home--left-sidebar-maximized',
      'pages-home--empty',
      'pages-home--loading',
      'pages-home--server-error',
      { title: 'Components/WorkspaceSidebar', sizes: ['1600'] },
    ],
  },

  // specs/Fleet-Balance/Fleet-Summary.md § WebUI presentation: the sidebar's
  // top row in every state, the fleet dialog and each drill-down.
  'fleet-pulse': {
    description: 'the fleet pulse strip, the fleet dialog and its drill-downs',
    entries: [{ title: 'Components/FleetPulse', sizes: ['1280'] }],
  },

  // specs/Design-System/WebUI/right-sidebar.md section 9 (abridged: its component stories by title).
  'states-right-sidebar': {
    description: 'the changes sidebar: five tabs, filters, AREQ cards, diffs, range comments',
    entries: [
      { id: 'pages-taskdetails--review-areqs', sizes: ALL },
      { id: 'pages-taskdetails--review-spec-changes', sizes: ['1280', '1920'] },
      { id: 'pages-taskdetails--review-implementation-details', sizes: ['1280', '1920'] },
      { id: 'pages-taskdetails--review-tests', sizes: ['1280', '1920'] },
      { id: 'pages-taskdetails--review-tests-wide', sizes: ['1600'] },
      { id: 'pages-taskdetails--review-code', sizes: ALL },
      { id: 'pages-taskdetails--code-wide', sizes: ['1600', '1920'] },
      { id: 'pages-taskdetails--code-wide-diff-only', sizes: ['1600', '1920'] },
      { id: 'pages-taskdetails--right-collapsed', sizes: ['1280'], themes: ['dark'] },
      { id: 'pages-home--with-changes-sidebar', sizes: ALL },
      { id: 'pages-home--changes-sidebar-maximized', sizes: ['1600'] },
      { id: 'pages-home--no-changes-sidebar', sizes: ['1280'] },
      ...SIDEBAR_POPUPS,
      { title: 'Changes/Sidebar', sizes: ['1600'] },
      { title: 'Changes/AREQ card', sizes: ['1600'] },
      { title: 'Changes/Files panel', sizes: ['1600'] },
      { title: 'Components/TaskDetails/FileDiff', sizes: ['1600'] },
      { title: 'Components/TaskDetails/DiffViewer', sizes: ['1600'] },
      { title: 'Components/TaskDetails/TaskDiffSummary', sizes: ['1600'] },
      { title: 'Components/TaskDetails/ModifiedFiles', sizes: ['1600'] },
      { title: 'Components/TaskDetails/ContextFilesPanel', sizes: ['1600'] },
    ],
  },

  'states-feed': {
    description: 'every feed row kind as a card story, and the feed at every verbosity',
    sizes: COMPONENT,
    entries: [
      { title: 'Components/TaskDetails/ActivityFeed' },
      { titlePrefix: 'Task Details/Cards/' },
      'pages-taskdetails--row-menu-open',
      'pages-taskdetails--streaming-feed',
    ],
  },

  'states-instruction-card': {
    description: 'the instruction card: every composer and indicator state',
    sizes: COMPONENT,
    entries: [{ title: 'Task Details/InstructionsCard' }, ...INSTRUCTION_CARD_POPUPS],
  },

  'states-status-bar': {
    description: 'the status bar: no input, one, twelve items, the inbox open',
    sizes: COMPONENT,
    entries: [
      'shell-top-bar--status-bar-row',
      'shell-top-bar--status-bar-no-input',
      'shell-top-bar--status-bar-one-item',
      'shell-top-bar--status-bar-twelve-items',
      'shell-top-bar--status-bar-inbox-open',
      'shell-top-bar--status-bar-all-shortcuts-open',
      { title: 'Components/Layout/Footer' },
      { id: 'pages-taskdetails--inbox-list-open', sizes: PAGE_SIZES },
    ],
  },

  'states-feedback': {
    description: 'every feedback state: rows, forms, failures, the Questions page',
    sizes: PAGE_SIZES,
    entries: [
      { title: 'Pages/TaskDetails/Questions' },
      ...FEEDBACK_POPUPS,
      'pages-taskdetails--feedback-answer-fails',
    ],
  },

  'states-home': {
    description: 'the home page: new, open, loading, empty, error, not found, notices, sidebars',
    sizes: ALL,
    entries: [{ title: 'Pages/Home' }],
  },

  // specs/Design-System/WebUI/workspace-index.md section 9.
  'states-workspace-index': {
    description:
      'the workspace issues/AREQs browse page: tabs, sidebars, grid (a click opens the contents sidebar), loading, not hosted; the switcher counters',
    sizes: PAGE_SIZES,
    entries: [
      { id: 'pages-workspace-index--issues', sizes: ALL },
      { id: 'pages-workspace-index--areqs-grid', sizes: ALL },
      { title: 'Pages/Workspace Index' },
      { id: 'components-workspaceswitcher--with-index-counters', sizes: COMPONENT },
      { id: 'components-workspaceswitcher--index-counters-loading', sizes: COMPONENT },
      // The counters in the in-page popups.
      { id: 'pages-taskdetails--workspace-switcher-open', sizes: COMPONENT },
      { id: 'shell-top-bar--workspace-switcher-open', sizes: COMPONENT },
    ],
  },

  // specs/WebUI-PRD.md WNOTES-AREQ1: the Notes page, a browse page.
  'states-notes-page': {
    description:
      'the Notes page: the list, a focused note, empty, failed, a failed transcription, a deleted audio',
    sizes: PAGE_SIZES,
    entries: [{ title: 'Pages/Notes' }],
  },

  'states-task-details': {
    description: 'every Pages/TaskDetails story, and the page on a provider chat',
    sizes: PAGE_SIZES,
    entries: [{ title: 'Pages/TaskDetails' }, { title: 'Pages/TaskDetails/Chat history' }],
  },

  // specs/Design-System/WebUI/dashboard.md section 9.
  'states-dashboard': {
    description: 'the dashboard page and its cards',
    entries: [
      { id: 'pages-dashboard--default', sizes: ALL },
      { id: 'pages-dashboard--empty', sizes: ['900', '1600'] },
      { title: 'Components/TaskFeed/TaskFeedHeader', sizes: COMPONENT },
      { id: 'task-feed-taskcard--grid-1-task', sizes: ['1280', '1920'] },
      { id: 'task-feed-taskcard--grid-2-tasks', sizes: COMPONENT },
      { id: 'task-feed-taskcard--grid-3-tasks', sizes: ['1600'] },
      { id: 'task-feed-taskcard--grid-6-tasks', sizes: ['900', '1600'] },
      { id: 'task-feed-taskcard--all-states', sizes: ['1600'] },
      { id: 'task-feed-taskcard--phase-comparison', sizes: ['1600'] },
      { id: 'task-feed-taskcard--hero-research', sizes: COMPONENT },
      { id: 'task-feed-taskcard--hero-planning', sizes: COMPONENT },
      { id: 'task-feed-taskcard--hero-implementation', sizes: COMPONENT },
      { id: 'task-feed-taskcard--compact-running', sizes: COMPONENT },
      { id: 'task-feed-taskcard--compact-completed', sizes: COMPONENT },
    ],
  },

  'states-modals': {
    description: 'Advanced Launch and the other modals, every state',
    sizes: COMPONENT,
    entries: [
      { id: 'pages-taskdetails--advanced-launch-open', sizes: PAGE_SIZES },
      { id: 'pages-home--advanced-launch-open', sizes: PAGE_SIZES },
      { title: 'Task Feed/LaunchOptionsModal' },
      { title: 'Task Details/OutputInspectionModal' },
    ],
  },

  'states-settings': {
    description: 'Settings, the account limits, extras editors',
    sizes: PAGE_SIZES,
    entries: [
      { title: 'Pages/Settings' },
      { title: 'Components/Settings/ExtensionsDefaultEditors', sizes: COMPONENT },
    ],
  },

  'states-auth': {
    description: 'sign-in, device verification, invite accept, verify email',
    sizes: ['900', '1280'],
    entries: [{ titlePrefix: 'Pages/Auth/' }, { title: 'Pages/Sign In' }],
  },

  'states-arena-leaderboard': {
    description: 'Arena mode and the Leaderboard',
    sizes: PAGE_SIZES,
    entries: [{ title: 'Pages/Arena' }, { title: 'Pages/Leaderboard' }],
  },

  'states-portal-admin': {
    description: 'Portal, admin and marketplace pages',
    sizes: PAGE_SIZES,
    entries: [
      { title: 'Pages/Admin' },
      { title: 'Pages/Portal' },
      { title: 'Admin/FleetDashboard' },
      { titlePrefix: 'Components/Portal/' },
      { titlePrefix: 'Components/Marketplace/' },
      { titlePrefix: 'Platform/' },
    ],
  },
};
