/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The services the task details page ViewModel uses (specs/WebUI-Testing-
 * Architecture.md, WTA-AREQ3 and WTA-AREQ8). The ViewModel reaches the world
 * only through this object: the production route supplies the live
 * implementation (`live-services.ts`), and Storybook and tests supply a fake
 * over fixtures. "StoryBook is supposed to mock only services used by the
 * ViewModels" (operator, 2026-11-05): this interface is that list.
 *
 * Types only, so the ViewModel, the View and any fake may import it.
 */

import type { FetchKeyframes } from '@agent-harbor/webui-shared/lib/terminal-keyframes';
import type { Accessor } from 'solid-js';

import type { VoiceRecorder } from './composer-attachments';

import type { apiClient } from '../../lib/api.js';
import type { PlatformCapabilities } from '../../contexts/PlatformContext';
import type { StepUpRequirement } from '../../lib/data-access';
import type { CenterView } from '../../viewmodel/center-view-vm';
import type { SessionLinkDirectoryStore } from '../../state/session-link-directory-store';
import type { subscribeToSession } from '../../lib/sse-manager.js';
import type { ComposerAutocompleteService } from '@agent-harbor/webui-shared/viewmodel/autocomplete-vm';
import type { StatusChipsServices } from '@agent-harbor/webui-shared/viewmodel/status-chips-vm';
import type { ContextBreakdownServices } from '@agent-harbor/webui-shared/viewmodel/context-breakdown-vm';
import type { AccountPopupServices } from '@agent-harbor/webui-shared/viewmodel/account-popup-vm';
import type { ChatHistorySessionDetailDto } from './history-types';
import type { WorkspaceSwitcherServices } from '../../viewmodel/workspace-switcher-services';
import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import type { WorkspaceSidebarServices } from '../../components/sidebar/workspace-sidebar-services';
import type { SessionModelsService } from './session-models';
import type {
  RecordingEventSource,
  TerminalSocket,
} from '../../components/task-details/TerminalPanel';
import type { SubprocessTerminalActions } from '../../components/task-details/SubprocessTerminalEmbed';
import type { LlmTrafficServices } from '../../components/llm-traffic/llm-traffic-services';
import type { SessionSearchServices } from '@agent-harbor/webui-shared/lib/session-search-results';

/** The REST client; a fake implements the methods the page calls. */
export type TaskDetailsApi = typeof apiClient;

/** The live session event subscription (one multiplexed SSE per session). */
export type SessionEvents = typeof subscribeToSession;

/** The encrypted chat-history read of a chat the route names (its transcript). */
export interface HistoryService {
  /** One chat transcript; `stepUp` is set when the daemon asks for a step-up. */
  detail(
    sessionId: string,
  ): Promise<{ detail: ChatHistorySessionDetailDto | null; stepUp: StepUpRequirement | null }>;
}

/** The viewer's remembered choices, kept per browser. */
export interface PreferencesService {
  readCenterView(): CenterView | null;
  writeCenterView(view: CenterView): void;
}

/** The router, as the page needs it. The route builds this from its hooks. */
export interface RouterService {
  /** The route's id parameter (a task, session or chat id). */
  routeId: Accessor<string | undefined>;
  navigate(path: string): void;
  /** The URL's query parameters (`?at=` names a moment of the session). */
  searchParams: Accessor<Record<string, string | string[] | undefined>>;
  setSearchParams(
    params: Record<string, string | undefined>,
    options?: { replace?: boolean },
  ): void;
}

/** The clipboard, as the page writes it. */
export interface ClipboardService {
  /** Resolves once copied; rejects when the clipboard refuses (no permission). */
  writeText(text: string): Promise<void>;
}

export interface TaskDetailsServices {
  api: TaskDetailsApi;
  events: SessionEvents;
  history: HistoryService;
  /** The left sidebar's services, the same as the home page's. */
  sidebar: WorkspaceSidebarServices;
  /** The sessions terminal links may name, app-wide (specs/WebUI-Terminal-Links.md). */
  terminalLinkDirectory: SessionLinkDirectoryStore;
  preferences: PreferencesService;
  /**
   * The status-row chips' reads: the `show_real_cost` preference and the session's
   * usage-summary stream (WPAR-AREQ1, WPAR-AREQ2).
   */
  statusChips: StatusChipsServices;
  /**
   * The context popup's ask of `GET /api/v1/sessions/{id}/context-breakdown` and the clock that
   * counts the cache's time left down (WPAR-AREQ2). Asked on open and on Refresh only.
   */
  contextBreakdown: ContextBreakdownServices;
  /**
   * The runway chip's and the account popup's reads and the account switch
   * (WPAR-AREQ3): `GET /api/v1/account-limits`, `GET /api/v1/account-picker`
   * and `POST /api/v1/sessions/{id}/account-switch`. Absent: no runway chip.
   */
  account?: AccountPopupServices;
  router: RouterService;
  /**
   * The composer's completion (WAC-AREQ6): production, the REST routes;
   * Storybook, the stand-in. Absent: no completion.
   */
  autocomplete?: ComposerAutocompleteService;
  /** The workspace switcher, the breadcrumb's first crumb; absent: the task's workspace alone. */
  workspaceSwitcher?: WorkspaceSwitcherServices;
  /**
   * The top bar search box's session search and the values it completes
   * (specs/Hub-Synced-Session-Search.md, HSS4). Production: the REST routes;
   * Storybook: the stand-in. Absent: the box searches the workspace's
   * documents only.
   */
  search?: SessionSearchServices;
  /**
   * The right sidebar's reads and writes (the changes sidebar in the branch
   * scope, RS-AREQ9..14): the AREQ ledger, the branch's changes and the
   * milestones it changes. Production: the REST routes; Storybook: the stand-in.
   */
  changes: ChangesApi;
  /**
   * Records the composer's voice messages (the instructions card's microphone
   * button). Production: the browser's microphone; Storybook: a stand-in clip.
   * Absent: no microphone button.
   */
  voice?: VoiceRecorder;
  /**
   * Writes text to the clipboard (the pie popup's copy-branch button).
   * Production: the browser's clipboard; Storybook: a stand-in that records
   * the copies and can refuse. Absent: no copy button.
   */
  clipboard?: ClipboardService;
  /**
   * The main session's model: the catalog of agent software and models, the
   * live model switch, the stop-and-resume agent switch, and the spend per
   * model with the sub-agents (the instructions card's centre group).
   * Production: the REST routes; Storybook: the stand-in. Absent: the model
   * shows as text only.
   */
  models?: SessionModelsService;
  /**
   * The session's LLM traffic (the LLM view, TDP-AREQ24, and the view
   * switch's availability check). Production: the REST routes; Storybook: a
   * recorded run. Absent: read through `api`.
   */
  llmTraffic?: LlmTrafficServices;
  /**
   * The terminal's recording playback: opens the `GET …/pty` stream of a
   * session that has ended (the TUI view's replay). Production: absent, the
   * browser's `EventSource`; Storybook: a stand-in replaying a recorded run.
   */
  terminal?: {
    createEventSource(url: string): RecordingEventSource;
    /**
     * Opens the live terminal's socket of a running session (the TUI view).
     * Production: absent, the browser's `WebSocket`; Storybook: a stand-in
     * replaying a recorded run.
     */
    createSocket?(url: string): TerminalSocket;
    /**
     * The terminal at a moment (TDP-AREQ7's scrub): `GET …/recording/keyframes`.
     * Production: absent, the REST route; Storybook: the recording's keyframes.
     */
    keyframes?(sessionId: string): FetchKeyframes;
  };
  /**
   * Interactive backgrounded subprocess terminal & actions (Anti-Halting UI).
   * Production: backed by `/api/v1/sessions/{id}/subprocesses/{cmd}/terminal`
   * and `/commands/{cmd}/{keys,hand-back,kill}`; Storybook: a stand-in socket.
   */
  subprocesses?: SubprocessTerminalActions;
  platform: {
    capabilities: Accessor<PlatformCapabilities>;
    /** A browser signed in to a hub: the menu offers Sign out (WSIGN-AREQ3), as the Navbar's does. */
    signedInToHub?: Accessor<boolean>;
  };
}
