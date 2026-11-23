/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ActivityTimeline -- Main container for the activity timeline.
 *
 * This component displays the activity timeline using the ActivityTimelineVM
 * for state management. It provides virtual scrolling for performance,
 * fork point visualization, auto-follow indicator functionality, and
 * comprehensive accessibility features.
 *
 * **M0.6 Implementation**: Core timeline component for task details view.
 * **M13 Implementation**: Accessibility and performance enhancements.
 *
 * **Accessibility Features (WCAG 2.1 AA)**:
 * - Full keyboard navigation (Arrow Up/Down, Home/End, Enter, Escape)
 * - ARIA live region for new activity announcements
 * - role="feed" with aria-busy for loading states
 * - role="article" for each activity card
 * - Reduced motion support via prefers-reduced-motion media query
 * - Focus management with visible focus indicators
 *
 * **Performance Features**:
 * - Virtual scrolling for large activity lists
 * - Lazy loading of card content
 * - Efficient DOM updates with SolidJS reactivity
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-surface-page)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Surface: #1f2937 (bg-gray-850)
 * - Borders: #1f2937 (gray-800)
 * - Text Primary: #ffffff
 * - Text Secondary: #d1d5db (gray-300)
 * - Animations: 0.2s for interactions (disabled when prefers-reduced-motion)
 *
 * **References**:
 * - https://www.w3.org/WAI/ARIA/apg/patterns/feed/
 * - https://developer.mozilla.org/en-US/docs/Web/Accessibility/ARIA/Roles/feed_role
 */

import {
  createSignal,
  createEffect,
  createMemo,
  onCleanup,
  on,
  untrack,
  For,
  Show,
  type Accessor,
  type JSX,
} from 'solid-js';

import { modelDisplayName, modelLabel } from '../../lib/model-display-name.js';
import { createStickToBottom } from '../../lib/stick-to-bottom.js';
import { useActivityTimeline, type SSEConnectionState } from '../../hooks/useActivityTimeline.js';
import type { SessionEventSubscriber } from '../../lib/sse-manager.js';
import type {
  SessionEvent,
  SessionStatus,
  AgentQuestionAnswer,
  SessionAgentQuestionKind,
  SessionAgentQuestionOption,
} from '../../api.js';
import {
  useReducedMotion,
  useFocusManagement,
  useKeyboardNavigation,
  useScreenReaderAnnouncements,
  generateCardAriaLabel,
  generateNewActivityAnnouncement,
} from '../../hooks/useAccessibility.js';
import { createRowVirtualizer } from '../../hooks/createRowVirtualizer.js';
import {
  presentActivity,
  rowEvents,
  rowIndexAtOrAfter,
  type ActivityRow,
  type Verbosity,
} from '../../lib/activity-presentation.js';
import { Present } from '../common/Present.js';
import {
  ActivityCompactRow,
  ActivityGroupHeader,
  ActivityHiddenMarker,
  ActivityPlainRow,
  ActivitySubAgentRow,
  ActivityRowMenu,
  ActivityTechnicalRow,
  isClamped,
  type ActivityRowMenuItem,
} from './ActivityRows.js';
import type {
  ActivityTimelineVM,
  ActivityCard as ActivityCardType,
} from '../../viewmodel/activity-timeline-vm.js';
import { TimelineSearchVM } from '../../viewmodel/timeline-search-vm.js';
import { ActivityCard } from './ActivityCard.js';
import type { OpenFileLinkHandler } from './LinkifiedText.js';
import type { LinkSpan } from '../../lib/hit-test.js';
import { BranchInsertionPoint } from './BranchInsertionPoint.js';
import { HeroCard } from './HeroCard.js';
import { TimelineSearchOverlay } from './TimelineSearchOverlay.js';
import { ThoughtCard } from './cards/ThoughtCard.js';
import { RanCard } from './cards/RanCard.js';
import { EditedCard } from './cards/EditedCard.js';
import { ReadCard } from './cards/ReadCard.js';
import { DeletedCard } from './cards/DeletedCard.js';
import { UserCard } from './cards/UserCard.js';
import { TaskCompletedCard } from './cards/TaskCompletedCard.js';
import { PlanCard, type PlanEntry, type PlanEntryPriority } from './cards/PlanCard.js';
import { LlmRequestCard } from './cards/LlmRequestCard.js';
import { isTerminalStatus } from '@agent-harbor/sse-client';
import { AgentQuestionCard } from './cards/AgentQuestionCard.js';
import { HeroCardVM } from '../../viewmodel/hero-card-vm.js';
import {
  DelegationActivityCard,
  displayOrchestrationKind,
  OrchestrationActivityCard,
  SubAgentActivityCard,
} from './HarnessActivityCards.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the ActivityTimeline component.
 */
export interface ActivityTimelineProps {
  /**
   * The agent's display name (its model, else its agent), the sender of the
   * agent's rows: the April chat-style feed (specs/WebUI-PRD.md, "Cards use a
   * chat-style layout with sender avatar and name"), "Opus 4.7 · edited 3
   * files". Absent: each row is headed by its type label (EDITED, RAN).
   * The operator's rows are "You". A row whose event names the model that
   * produced it (a sub-agent on another model) is headed by that model.
   */
  agentName?: string | undefined;
  /** The session's model id: the tooltip of `agentName` when it names that model. */
  agentModel?: string | undefined;
  /** Session ID to subscribe to for SSE events; explicit undefined clears route ownership. */
  sessionId?: string | undefined;
  /** Authoritative REST status. Terminal sessions render without live SSE or stop actions. */
  sessionStatus?: SessionStatus;
  /** Initial REST-provided events to render before live SSE events arrive */
  initialEvents?: SessionEvent[] | Accessor<SessionEvent[]>;
  /** Authoritative owner of the current initial-event batch. */
  initialEventsOwnerSessionId?: string | undefined | Accessor<string | undefined>;
  /** Host-provided SSE subscription bridge. */
  subscribeToSessionEvents?: SessionEventSubscriber;
  /** Callback when an event card is selected */
  onEventSelect?: (eventId: string) => void;
  /** Callback when the hero stop button is clicked */
  onHeroStop?: () => void;
  /** Reports a terminal status received from the live event stream to the route owner. */
  onSessionTerminal?: (status: SessionStatus) => void;
  /** Callback when a branch insertion point is clicked */
  onBranch?: (position: number, momentId?: string) => void;
  /**
   * Callback when a human answers an inline blocking `agentQuestion` card
   * (AQA M6). The host delivers the answer via `ApiClient.answerQuestion`,
   * which unblocks the agent. `requestId` is the question's originating id.
   */
  onAnswerQuestion?: (requestId: string, answer: AgentQuestionAnswer) => void | Promise<void>;
  /**
   * Click-to-open handler: invoked with the resolved target when a detected
   * file-path link in activity text (thought / command output) is clicked.
   */
  onOpenFileLink?: OpenFileLinkHandler;
  /** The LLM-request card's "Open in RAW LLM" (LTV-AREQ7), with the call's moment (Unix ms). */
  onOpenInRawLlm?: (atMs: number) => void;
  /** Optional class name for the container */
  class?: string;
  /** Whether to enable virtual scrolling (default: true for large lists) */
  enableVirtualScroll?: boolean;
  /** Threshold for enabling virtual scrolling (default: 50 cards) */
  virtualScrollThreshold?: number;
  /** Focus the first card at or after this moment (Unix ms); see the view's prop. */
  focusTimestampMs?: number | undefined;
  /** The verbosity the feed presents the session's events at (AFP-AREQ4). */
  verbosity?: Verbosity;
  /** An event that leads the timeline (the view's `leading`). */
  leading?: JSX.Element;
}

/**
 * Props for the ActivityTimelineView component (pure presentational).
 */
export interface ActivityTimelineViewProps {
  /** The sender of the agent's rows (see ActivityTimelineProps). */
  agentName?: string | undefined;
  /** The session's model id, the sender's tooltip (see ActivityTimelineProps). */
  agentModel?: string | undefined;
  /** Session ID represented by this timeline; explicit undefined denotes no focused session. */
  sessionId?: string | undefined;
  /** The timeline ViewModel instance */
  timeline: ActivityTimelineVM;
  /** Monotonic signal used when the stable ViewModel instance mutates. */
  updateTrigger?: number;
  /** Whether the connection is loading */
  isLoading: boolean;
  /** Current connection state */
  connectionState: SSEConnectionState;
  /** Connection error if any */
  error: Error | null;
  /** Whether auto-follow is paused (user scrolled up) */
  isAutoFollowPaused: boolean;
  /** Number of new events that arrived while auto-follow was paused */
  unseenEventCount: number;
  /** Callback when an event is selected */
  onEventSelect?: (eventId: string) => void;
  /** Callback to jump to latest event */
  onJumpToLatest: () => void;
  /** Callback when scroll position changes */
  onScroll: (scrollTop: number, scrollHeight: number, clientHeight: number) => void;
  /**
   * Following the bottom turned on or off (createStickToBottom): off on any
   * scroll up by the user, on again at the very bottom.
   */
  onFollowChange?: (following: boolean) => void;
  /** Optional class name */
  class?: string;
  /** Whether to enable virtual scrolling */
  enableVirtualScroll?: boolean;
  /** Threshold for enabling virtual scrolling */
  virtualScrollThreshold?: number;
  /** ID of the hero card (last active card) or null */
  heroCardId?: string | null;
  /** Elapsed time in ms for the hero card */
  heroElapsedMs?: number;
  /** Whether the hero card is actively running */
  heroIsRunning?: boolean;
  /** Callback when hero stop button is clicked */
  onHeroStop?: () => void;
  /** Callback when a branch insertion point is clicked */
  onBranch?: (position: number, momentId?: string) => void;
  /** Terminal sessions cannot have a pending question, even with partial history. */
  questionsResolved?: boolean;
  /** Callback when a human answers an inline blocking `agentQuestion` card. */
  onAnswerQuestion?: (requestId: string, answer: AgentQuestionAnswer) => void | Promise<void>;
  /** Click-to-open handler for detected file-path links in activity text. */
  onOpenFileLink?: OpenFileLinkHandler;
  /** The LLM-request card's "Open in RAW LLM" (LTV-AREQ7). */
  onOpenInRawLlm?: (atMs: number) => void;
  /**
   * Focus the first card at or after this moment (Unix milliseconds) once it
   * has arrived: the LLM traffic page's "Show in session timeline" link
   * (`/tasks/{id}?at=<ms>`, `specs/LLM-Traffic-Visualizer.md` § "WebUI page").
   */
  focusTimestampMs?: number | undefined;
  /** Whether branching is disabled (e.g., during processing) */
  branchingDisabled?: boolean;
  /** A seek (`focusTimestampMs`) landed: the moment and the row it put at the top. */
  onSeeked?: (moment: number, rowKey: string | undefined) => void;
  /**
   * The session's events at a verbosity: the feed shows their rows
   * (coalesced, hidden, merged; AFP). Absent: one row per card.
   */
  presentation?: FeedPresentation | undefined;
  /**
   * An event that leads the timeline, before the session's own events: the
   * task page's starting point (STARTED), which no session event carries.
   * Read once, when the timeline is created: the element keeps itself up to
   * date, and a re-read on every hero tick would rebuild it (and close it).
   */
  leading?: JSX.Element;
}

// =============================================================================
// Constants
// =============================================================================

/** Default threshold for enabling virtual scrolling */
const DEFAULT_VIRTUAL_SCROLL_THRESHOLD = 200;

/**
 * The session's events and the level the feed presents them at
 * (specs/Activity-Feed-Presentation.md): the feed renders their rows, each
 * fact with its card where it has one.
 */
export interface FeedPresentation {
  /** The session's events, in order. */
  events: readonly SessionEvent[];
  /** The card an event made or was merged into (by the event's index), if any. */
  cardIdOf: (eventIndex: number) => string | undefined;
  /** The verbosity, 0–3 (AFP-AREQ4). */
  verbosity: Verbosity;
}

/** One item of the feed's list: a row (with its card, when it has one) or a card. */
interface FeedItem {
  key: string;
  depth: number;
  row?: ActivityRow;
  card?: ActivityCardType;
  /** The card's index in the timeline's cards; -1 for none. */
  cardIndex: number;
  resolved: boolean;
  /** The hidden run right after this row: what "Show hidden events here" reveals. */
  hiddenNext?: ActivityRow;
  /** The item is the hero card (the last active card). */
  hero?: boolean;
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Formats a timestamp for display.
 *
 * @param date - The date to format
 * @returns Formatted time string (HH:MM:SS)
 */
/**
 * The first card at or after `moment` (Unix ms), or `undefined` while none
 * has arrived. Event times have whole-second resolution, so the moment is
 * compared at that resolution.
 */
export function cardIndexAtMoment(
  cards: readonly { timestamp: Date }[],
  moment: number,
): number | undefined {
  const second = Math.floor(moment / 1000) * 1000;
  const index = cards.findIndex(card => card.timestamp.getTime() >= second);
  return index === -1 ? undefined : index;
}

// One formatter: `toLocaleTimeString` builds one per call, which a seek that
// renders a screenful of rows pays for every row.
const TIME_FORMAT = new Intl.DateTimeFormat('en-US', {
  hour12: false,
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
});

function formatTimestamp(date: Date): string {
  return TIME_FORMAT.format(date);
}

/**
 * Gets a brief summary of a card's content for announcements.
 *
 * @param card - The activity card
 * @returns Brief summary string
 */
function getCardSummary(card: ActivityCardType, questionsResolved = false): string {
  const content = card.content as Record<string, unknown>;

  switch (card.type) {
    case 'agent-question':
      return `Agent question ${questionsResolved || content['answered'] === true ? 'resolved' : 'pending'}: ${content['prompt'] ?? ''}`;
    case 'thought': {
      const text = (content['text'] as string) ?? '';
      // Truncate for announcement
      return text.length > 50 ? `${text.slice(0, 50)}...` : text;
    }
    case 'ran': {
      const command = (content['command'] as string) ?? '';
      return command.length > 40 ? `${command.slice(0, 40)}...` : command;
    }
    case 'edited': {
      const files = (content['files'] as Array<{ path: string }>) ?? [];
      return files[0]?.path ?? 'file';
    }
    case 'read': {
      const files = (content['files'] as Array<{ path: string }>) ?? [];
      return files[0]?.path ?? 'file';
    }
    case 'deleted': {
      const files = (content['files'] as Array<{ path: string }>) ?? [];
      return files[0]?.path ?? 'file';
    }
    case 'user': {
      const message = (content['message'] as string) ?? '';
      return message.length > 50 ? `${message.slice(0, 50)}...` : message;
    }
    case 'completed': {
      return (content['summary'] as string) ?? 'Task completed';
    }
    case 'plan': {
      const entries = (content['entries'] as Array<{ content: string }>) ?? [];
      const first = entries[0]?.content ?? 'Plan';
      return entries.length > 1 ? `${first} (+${entries.length - 1} more)` : first;
    }
    case 'llm-request': {
      // Spoken and announced: the model's name, never its raw id.
      const model = modelLabel(content['model'] as string | undefined) || 'LLM';
      const inputTokens = (content['inputTokens'] as number) ?? 0;
      const outputTokens = (content['outputTokens'] as number) ?? 0;
      return `${model} (${(inputTokens + outputTokens).toLocaleString()} tokens)`;
    }
    case 'sub-agent': {
      const latestActivity = (content['latestActivity'] as string) ?? '';
      const subAgentId = (content['subAgentId'] as string) ?? '';
      return latestActivity || `Sub-agent ${subAgentId}`;
    }
    case 'delegation': {
      const kind = (content['kind'] as string) ?? '';
      const description = (content['description'] as string) ?? '';
      return `Delegation ${kind}: ${description}`;
    }
    case 'orchestration': {
      const kind = (content['kind'] as string) ?? '';
      const description = (content['description'] as string) ?? '';
      const label = displayOrchestrationKind(kind);
      return description ? `${label}: ${description}` : label;
    }
    default:
      return 'Activity';
  }
}

/**
 * Renders the appropriate card type based on the activity card type.
 *
 * @param card - The activity card to render
 * @param isDimmed - Whether the card should be dimmed (after fork point)
 * @param _onSelect - Callback when the card is selected (reserved for future use)
 * @returns JSX element for the card
 */
function renderCardContent(
  card: ActivityCardType,
  isDimmed: boolean,
  _onSelect?: (eventId: string) => void,
  onAnswerQuestion?: (requestId: string, answer: AgentQuestionAnswer) => void | Promise<void>,
  onOpenFileLink?: OpenFileLinkHandler,
  questionsResolved?: boolean,
  row: {
    index?: number;
    agentName?: string | undefined;
    agentModel?: string | undefined;
    /** The presentation's row is the agent's message (AFP-AREQ5): an agent row, not a thought. */
    message?: boolean;
    /** The model serving the session at the row (the presentation's), the sender's name. */
    model?: string | undefined;
    /** The LLM-request card's "Open in RAW LLM". */
    onOpenInRawLlm?: ((atMs: number) => void) | undefined;
  } = {},
): JSX.Element {
  const timestamp = formatTimestamp(card.timestamp);
  // The chat-style row: the agent's name heads its rows, and every other row
  // gets a faint tint, so the feed reads as a transcript (April design). The
  // sender is the model that produced the event when the event names one (a
  // sub-agent on another model), else the session's; its tooltip, the full id.
  const index = row.index;
  const ownModel = modelDisplayName(card.model) || modelDisplayName(row.model);
  const ownModelId = modelDisplayName(card.model) ? card.model : row.model;
  // An agent message always names its sender: the model, else the agent.
  const sender = ownModel || row.agentName || (row.message ? 'Agent' : undefined);
  const senderTitle = ownModel ? ownModelId : row.agentModel;
  const content = card.content as Record<string, unknown>;
  const linkSpans = content['linkSpans'] as LinkSpan[] | undefined;

  switch (card.type) {
    case 'thought': {
      const thoughtText = (content['text'] as string) ?? '';
      const thoughtProps: import('./cards/ThoughtCard.js').ThoughtCardProps = {
        thought: thoughtText,
        timestamp,
        isDimmed,
        index,
      };
      if (row.message) thoughtProps.message = true;
      if (sender !== undefined) thoughtProps.senderName = sender;
      if (senderTitle !== undefined) thoughtProps.senderTitle = senderTitle;
      if (linkSpans !== undefined) thoughtProps.linkSpans = linkSpans;
      if (onOpenFileLink !== undefined) thoughtProps.onOpenFileLink = onOpenFileLink;
      return <ThoughtCard {...thoughtProps} />;
    }

    case 'ran': {
      const command = (content['command'] as string) ?? '';
      const output = (content['output'] as string) ?? '';
      const exitCode = content['exitCode'] as number | undefined;
      const pipelineStages = content['pipelineStages'] as
        | Array<{
            command: string;
            exitCode: number | null;
            outputBytes: number;
            skipped: boolean;
          }>
        | undefined;
      const isRunning = exitCode === undefined;

      // Build props object to handle optional properties correctly
      const ranProps: import('./cards/RanCard.js').RanCardProps = {
        command,
        timestamp,
        isDimmed,
        isRunning,
        index,
      };
      if (sender !== undefined) ranProps.senderName = sender;
      if (senderTitle !== undefined) ranProps.senderTitle = senderTitle;
      if (output) ranProps.output = output;
      if (exitCode !== undefined) ranProps.exitCode = exitCode;
      if (pipelineStages !== undefined) ranProps.pipelineStages = pipelineStages;
      if (linkSpans !== undefined) ranProps.linkSpans = linkSpans;
      if (onOpenFileLink !== undefined) ranProps.onOpenFileLink = onOpenFileLink;

      return <RanCard {...ranProps} />;
    }

    case 'edited': {
      const files =
        (content['files'] as Array<{
          path: string;
          additions: number;
          deletions: number;
        }>) ?? [];
      // Map the SSE data shape (additions/deletions) to EditedCard's prop shape (linesAdded/linesRemoved)
      const editedFiles = files.map(f => ({
        path: f.path,
        linesAdded: f.additions,
        linesRemoved: f.deletions,
      }));
      return (
        <EditedCard
          files={editedFiles}
          timestamp={timestamp}
          isDimmed={isDimmed}
          index={index}
          {...(sender !== undefined ? { senderName: sender } : {})}
          {...(senderTitle !== undefined ? { senderTitle } : {})}
        />
      );
    }

    case 'read': {
      const files =
        (content['files'] as Array<{
          path: string;
          lineRange?: { start: number; end: number };
        }>) ?? [];
      // Map lineRange to ReadCard's startLine/endLine format
      const readFiles = files.map(f => ({
        path: f.path,
        ...(f.lineRange ? { startLine: f.lineRange.start, endLine: f.lineRange.end } : {}),
      }));
      return (
        <ReadCard
          files={readFiles}
          timestamp={timestamp}
          isDimmed={isDimmed}
          index={index}
          {...(sender !== undefined ? { senderName: sender } : {})}
          {...(senderTitle !== undefined ? { senderTitle } : {})}
        />
      );
    }

    case 'deleted': {
      const files = (content['files'] as Array<{ path: string }>) ?? [];
      return (
        <DeletedCard
          files={files.map(f => f.path)}
          timestamp={timestamp}
          isDimmed={isDimmed}
          index={index}
          senderName={sender}
          senderTitle={senderTitle}
        />
      );
    }

    case 'user': {
      const message = (content['message'] as string) ?? '';
      const inputType = (content['inputType'] as 'text' | 'audio') ?? 'text';
      const userName = content['userName'] as string | undefined;
      const isConfirmed = content['isConfirmed'] as boolean | undefined;

      // Build props object, only including optional properties when defined
      // (respects exactOptionalPropertyTypes)
      const userProps: import('./cards/UserCard.js').UserCardProps = {
        content: message,
        inputType,
        timestamp,
        index,
      };
      if (isDimmed) userProps.isDimmed = isDimmed;
      if (userName !== undefined) userProps.userName = userName;
      if (isConfirmed !== undefined) userProps.isConfirmed = isConfirmed;

      return <UserCard {...userProps} />;
    }

    case 'completed': {
      const summary = (content['summary'] as string) ?? 'Task completed';
      return (
        <TaskCompletedCard
          summary={summary}
          timestamp={timestamp}
          isDimmed={isDimmed}
          index={index}
        />
      );
    }

    case 'plan': {
      const entries =
        (content['entries'] as Array<{
          content: string;
          status: string;
          priority?: string;
        }>) ?? [];
      const isUpdate = (content['isUpdate'] as boolean) ?? false;

      const planEntries = entries.map((e): PlanEntry => {
        const base = {
          content: e.content,
          status: (e.status as PlanEntry['status']) ?? 'pending',
        };
        return e.priority !== undefined
          ? { ...base, priority: e.priority as PlanEntryPriority }
          : base;
      });

      const planProps: import('./cards/PlanCard.js').PlanCardProps = {
        entries: planEntries,
        timestamp,
        isDimmed,
      };
      if (isUpdate) planProps.isUpdate = isUpdate;

      return <PlanCard {...planProps} />;
    }

    case 'llm-request': {
      const model = (content['model'] as string) ?? '';
      const messageCount = (content['messageCount'] as number) ?? 0;
      const responseSummary = (content['responseSummary'] as string) ?? '';
      const hasToolCalls = (content['hasToolCalls'] as boolean) ?? false;
      const inputTokens = (content['inputTokens'] as number) ?? 0;
      const outputTokens = (content['outputTokens'] as number) ?? 0;
      const isSessionTied = (content['isSessionTied'] as boolean) ?? true;
      const rawTimestamp = content['rawTimestamp'] as number | undefined;

      const llmProps: import('./cards/LlmRequestCard.js').LlmRequestCardProps = {
        model,
        messageCount,
        responseSummary,
        hasToolCalls,
        inputTokens,
        outputTokens,
        isSessionTied,
        timestamp,
      };
      if (rawTimestamp !== undefined) llmProps.rawTimestamp = rawTimestamp;
      if (isDimmed) llmProps.isDimmed = isDimmed;
      if (row.onOpenInRawLlm) {
        const open = row.onOpenInRawLlm;
        llmProps.onOpenInRawLlm = () => open(card.timestamp.getTime());
      }

      return <LlmRequestCard {...llmProps} />;
    }

    case 'sub-agent': {
      const subAgentId = (content['subAgentId'] as string) ?? '';
      const parentSessionId = (content['parentSessionId'] as string) ?? '';
      const latestActivity = (content['latestActivity'] as string) ?? '';
      const activityLines = content['activityLines'] as string[] | undefined;
      const status = content['status'] as
        | 'spawned'
        | 'running'
        | 'completed'
        | 'failed'
        | undefined;
      const eventCount = content['eventCount'] as number | undefined;
      const isActive = content['isActive'] as boolean | undefined;

      const subAgentProps: import('./HarnessActivityCards.js').SubAgentActivityCardProps = {
        subAgentId,
        parentSessionId,
        latestActivity,
        timestamp,
      };
      if (activityLines !== undefined) subAgentProps.activityLines = activityLines;
      if (status !== undefined) subAgentProps.status = status;
      if (eventCount !== undefined) subAgentProps.eventCount = eventCount;
      if (isActive !== undefined) subAgentProps.isActive = isActive;
      if (isDimmed) subAgentProps.isDimmed = isDimmed;

      return <SubAgentActivityCard {...subAgentProps} />;
    }

    case 'delegation': {
      const delegationProps: import('./HarnessActivityCards.js').DelegationActivityCardProps = {
        kind: (content['kind'] as string) ?? 'step',
        description: (content['description'] as string) ?? '',
        activeSubAgents: (content['activeSubAgents'] as number) ?? 0,
        totalSubAgents: (content['totalSubAgents'] as number) ?? 0,
        timestamp,
      };
      if (isDimmed) delegationProps.isDimmed = isDimmed;
      return <DelegationActivityCard {...delegationProps} />;
    }

    case 'orchestration': {
      const orchestrationProps: import('./HarnessActivityCards.js').OrchestrationActivityCardProps =
        {
          kind: (content['kind'] as string) ?? 'session_event',
          description: (content['description'] as string) ?? '',
          timestamp,
        };
      const targetSessionId = content['targetSessionId'] as string | undefined;
      if (targetSessionId !== undefined) orchestrationProps.targetSessionId = targetSessionId;
      if (isDimmed) orchestrationProps.isDimmed = isDimmed;
      return <OrchestrationActivityCard {...orchestrationProps} />;
    }

    case 'agent-question': {
      const request = (content['request'] as string) ?? '';
      const kind = (content['kind'] as SessionAgentQuestionKind) ?? 'free_form';
      const prompt = (content['prompt'] as string) ?? '';
      const options = (content['options'] as SessionAgentQuestionOption[]) ?? [];

      const questionProps: import('./cards/AgentQuestionCard.js').AgentQuestionCardProps = {
        answered: questionsResolved || content['answered'] === true,
        request,
        kind,
        prompt,
        options,
        timestamp,
      };
      if (content['answer']) questionProps.answer = content['answer'] as AgentQuestionAnswer;
      if (content['submittedAnswer'])
        questionProps.submittedAnswer = content['submittedAnswer'] as AgentQuestionAnswer;
      if (isDimmed) questionProps.isDimmed = isDimmed;
      if (onAnswerQuestion) {
        questionProps.onSubmit = answer => onAnswerQuestion(request, answer);
      }

      return <AgentQuestionCard {...questionProps} />;
    }

    default:
      return (
        <ActivityCard type="thought" title="Activity" timestamp={timestamp} isDimmed={isDimmed}>
          <div class="text-sm text-secondary">{JSON.stringify(content, null, 2)}</div>
        </ActivityCard>
      );
  }
}

// =============================================================================
// Pure Presentational Component
// =============================================================================

/**
 * Pure presentational view for the activity timeline.
 *
 * This component receives all state via props and renders the timeline UI
 * without any context reads or side effects.
 *
 * **Accessibility**: Implements the feed pattern as described in
 * https://www.w3.org/WAI/ARIA/apg/patterns/feed/
 */
export function ActivityTimelineView(props: ActivityTimelineViewProps): JSX.Element {
  // Read once (see the prop): component bodies are untracked.
  const leading = props.leading;
  const [answerVersion, setAnswerVersion] = createSignal(0);
  const handleAnswerQuestion = async (request: string, answer: AgentQuestionAnswer) => {
    const timeline = props.timeline;
    const deliver = props.onAnswerQuestion;
    if (!deliver) throw new Error('Answer delivery is no longer available.');
    await deliver(request, answer);
    // POST acknowledges transport only. The lifecycle reconciler resolves the
    // card on resume, including when SSE beats this HTTP response.
    for (const card of timeline.cards) {
      const content = card.content as Record<string, unknown>;
      if (card.type === 'agent-question' && content['request'] === request) {
        timeline.updateCard({
          ...card,
          content: {
            ...content,
            submittedAnswer: answer,
            answer: content['answerConfirmed'] === true ? answer : content['answer'],
          },
        });
      }
    }
    setAnswerVersion(version => version + 1);
  };
  // Scroll container ref
  const [scrollContainerRef, setScrollContainerRef] = createSignal<HTMLElement>();

  // Reduced motion preference
  const { prefersReducedMotion } = useReducedMotion();

  // Screen reader announcements
  const { announce, currentAnnouncement, currentPoliteness } = useScreenReaderAnnouncements({
    politeness: 'polite',
  });

  // The feed's items: with a presentation, the rows of the session's events at
  // the verbosity (AFP-AREQ1..4), expanded as the reader expanded them; else
  // one item per card.
  const [expanded, setExpanded] = createSignal<ReadonlySet<string>>(new Set());
  const [showAll, setShowAll] = createSignal<ReadonlySet<string>>(new Set());
  const toggleIn = (
    setter: (fn: (set: ReadonlySet<string>) => ReadonlySet<string>) => void,
    key: string,
    on?: boolean,
  ) =>
    setter(set => {
      const next = new Set(set);
      if (on ?? !next.has(key)) next.add(key);
      else next.delete(key);
      return next;
    });
  const rows = createMemo<ActivityRow[]>(() => {
    // The events and the level only: a card's update (the VM's trigger) does
    // not re-run the rules over the whole session.
    const presentation = props.presentation;
    if (!presentation) return [];
    return presentActivity(presentation.events, presentation.verbosity);
  });
  // The VM's cards, as a value that changes only when a card does: the VM
  // signals every change of its own (a scroll, the follow state) through the
  // same trigger, and the feed's items need not be rebuilt for those.
  const cardsNow = createMemo(
    () => {
      void props.updateTrigger;
      return [...props.timeline.cards];
    },
    [] as ActivityCardType[],
    {
      equals: (a, b) => a.length === b.length && a.every((card, index) => card === b[index]),
    },
  );
  const items = createMemo<FeedItem[]>(previous => {
    answerVersion();
    const cards = cardsNow();
    const resolved = props.questionsResolved ?? false;
    const presentation = props.presentation;
    let next: FeedItem[];
    if (!presentation) {
      next = cards.map((card, cardIndex) => ({
        key: card.id,
        depth: 0,
        card,
        cardIndex,
        resolved,
      }));
    } else {
      const indexById = new Map(cards.map((card, index) => [card.id, index]));
      const open = expanded();
      next = [];
      const walk = (list: readonly ActivityRow[], depth: number) => {
        list.forEach((row, position) => {
          const following = list[position + 1];
          const hiddenNext = following?.kind === 'hidden' ? following : undefined;
          // A hidden run with no marker takes no item until it is revealed.
          if (row.kind === 'hidden' && !row.marker && !open.has(row.id)) {
            return;
          }
          let cardIndex = -1;
          if (row.kind === 'event') {
            // The richest form of the row's facts (AREQ3b): an edit's diff
            // over the call that made it, else the row's main event's card.
            for (const event of [row.primary, ...row.events]) {
              const id = presentation.cardIdOf(event);
              const index = id === undefined ? undefined : indexById.get(id);
              if (index === undefined) continue;
              if (cardIndex === -1) cardIndex = index;
              const type = cards[index]!.type;
              if (type === 'edited' || type === 'deleted') {
                cardIndex = index;
                break;
              }
            }
          }
          const item: FeedItem = { key: row.id, depth, row, cardIndex, resolved };
          if (cardIndex >= 0) item.card = cards[cardIndex]!;
          if (hiddenNext) item.hiddenNext = hiddenNext;
          next.push(item);
          if (row.members.length && open.has(row.id)) walk(row.members, depth + 1);
        });
      };
      walk(rows(), 0);
    }
    // An item that did not change is the same object, so the list keeps its
    // DOM (and a pending question keeps the answer being typed).
    const previousByKey = new Map(previous?.map(item => [item.key, item]));
    const heroId = props.heroCardId;
    for (const item of next) item.hero = item.card !== undefined && item.card.id === heroId;
    return next.map(item => {
      const existing = previousByKey.get(item.key);
      return existing &&
        existing.row === item.row &&
        existing.card === item.card &&
        existing.depth === item.depth &&
        existing.cardIndex === item.cardIndex &&
        existing.resolved === item.resolved &&
        existing.hiddenNext === item.hiddenNext &&
        existing.hero === item.hero
        ? existing
        : item;
    });
  });
  const itemCount = createMemo(() => items().length);
  const itemIndex = createMemo(() => new Map(items().map((item, index) => [item, index])));

  // Card count for the container's data attribute (the cards the VM holds).
  const cardCount = createMemo(() => {
    void props.updateTrigger;
    answerVersion();
    return props.timeline.cards.length;
  });
  const isTimelineEmpty = createMemo(() => {
    void props.updateTrigger;
    answerVersion();
    return props.timeline.isEmpty && (props.presentation?.events.length ?? 0) === 0;
  });

  // The virtual list (only the rows near the viewport are in the DOM).
  const [listRef, setListRef] = createSignal<HTMLElement>();
  const virtualScrollThreshold = props.virtualScrollThreshold ?? DEFAULT_VIRTUAL_SCROLL_THRESHOLD;
  const shouldVirtualScroll = createMemo(
    () => props.enableVirtualScroll !== false && itemCount() > virtualScrollThreshold,
  );
  const virtual = createRowVirtualizer({
    keys: createMemo(() => items().map(item => item.key)),
    container: scrollContainerRef,
    list: listRef,
    enabled: shouldVirtualScroll,
  });

  // Focus management for keyboard navigation
  const focusManager = useFocusManagement({
    itemCount,
    wrap: false, // Don't wrap at boundaries for better UX
    initialIndex: -1,
    onFocusChange: index => {
      const item = items()[index];
      if (!item) return;
      const element = document.querySelector(`[data-row-key="${CSS.escape(item.key)}"]`);
      if (element && typeof element.scrollIntoView === 'function') {
        element.scrollIntoView({
          behavior: prefersReducedMotion() ? 'auto' : 'smooth',
          block: 'nearest',
        });
      } else {
        virtual.scrollToIndex(index, { align: 'center' });
      }
    },
  });

  const toggleRow = (item: FeedItem) => {
    if (item.row?.members.length) toggleIn(setExpanded, item.key);
  };

  // Keyboard navigation
  const { handleKeyDown } = useKeyboardNavigation(
    {
      onNext: () => focusManager.focusNext(),
      onPrevious: () => focusManager.focusPrevious(),
      onFirst: () => focusManager.focusFirst(),
      onLast: () => focusManager.focusLast(),
      onSelect: () => {
        // Expand the focused group. Rows are not selectable (operator, 2026-11-21).
        const item = items()[focusManager.focusedIndex()];
        if (item) toggleRow(item);
      },
      onCancel: () => {
        // Blur the timeline
        focusManager.clearFocus();
        scrollContainerRef()?.blur();
      },
    },
    {
      // Only use vertical navigation keys for feed pattern
      nextKeys: ['ArrowDown', 'j'],
      previousKeys: ['ArrowUp', 'k'],
      firstKeys: ['Home'],
      lastKeys: ['End'],
      selectKeys: ['Enter', ' '],
      cancelKeys: ['Escape'],
    },
  );

  // Follow-the-bottom (the operator, 2026-11-19): only the user's scroll up
  // turns it off, the very bottom turns it on, and the feed's own scrolls and
  // its growth never touch it (the shared createStickToBottom).
  const stick = createStickToBottom({
    onChange: value => props.onFollowChange?.(value),
    // The feed's card navigation (k and j, as ArrowUp and ArrowDown) scrolls.
    keys: { up: ['k'], down: ['j'] },
  });
  createEffect(() => {
    const container = scrollContainerRef();
    if (!container) return;
    onCleanup(stick.attach(container));
  });
  // `?at=<ms>` and the activity strip's seek (TDP-AREQ7): the first row at or
  // after the moment goes to the top, outlined briefly, once one has arrived.
  // Applied once per moment, so later events do not pull the view back. The
  // time→row index is a binary search over the rows' start times; the rows
  // around it are all the list renders. A seek stops following the bottom.
  const [seekKey, setSeekKey] = createSignal<string>();
  let seekOutline: ReturnType<typeof setTimeout> | undefined;
  onCleanup(() => clearTimeout(seekOutline));
  let focusedMoment: number | undefined;
  // The view before the first seek of a series: what a seek's end (a hover
  // preview left without a click, Back to live) returns to (TDP-AREQ7).
  let beforeSeek: { following: boolean; scrollTop: number } | undefined;
  createEffect(() => {
    void props.updateTrigger;
    const moment = props.focusTimestampMs;
    if (moment === undefined) {
      // No moment any more: back to where the reader was, or to the bottom
      // when the feed was following it. The next seek, even to the same
      // moment, seeks again.
      focusedMoment = undefined;
      const before = beforeSeek;
      beforeSeek = undefined;
      if (!before) return;
      setSeekKey(undefined);
      if (before.following) stick.resume('auto');
      else {
        const container = untrack(scrollContainerRef);
        if (container) container.scrollTop = before.scrollTop;
        virtual.update();
      }
      return;
    }
    if (focusedMoment === moment) return;
    const list = items();
    let index: number | undefined;
    if (props.presentation) {
      index = rowIndexAtOrAfter(
        list.map(item => ({ row: item.row! })),
        moment,
      );
    } else {
      index = cardIndexAtMoment(props.timeline.cards, moment);
    }
    if (index === undefined) return;
    focusedMoment = moment;
    beforeSeek ??= {
      following: stick.following(),
      scrollTop: untrack(scrollContainerRef)?.scrollTop ?? 0,
    };
    stick.pause();
    setSeekKey(list[index]?.key);
    clearTimeout(seekOutline);
    seekOutline = setTimeout(() => setSeekKey(undefined), 1500);
    virtual.scrollToIndex(index);
    // The rows it brought into view are measured on the next frame and the
    // ones above it may differ from their estimate: land on it again.
    const landed = index;
    requestAnimationFrame(() => {
      if (focusedMoment === moment) virtual.scrollToIndex(landed);
    });
    props.onSeeked?.(moment, list[index]?.key);
  });

  // The page asked to follow again (Jump to latest).
  createEffect(
    on(
      () => props.isAutoFollowPaused,
      (paused, wasPaused) => {
        if (wasPaused && !paused && !stick.following()) stick.resume('smooth');
      },
    ),
  );

  // The reader's place: the first event of the row at the top of the viewport
  // and how far that row is scrolled past. A change of the verbosity puts the
  // row that now holds that event back in the same place (AFP-AREQ4).
  let anchor: { event: number; delta: number } | undefined;
  const recordAnchor = () => {
    const top = virtual.topRow();
    const row = top ? items()[top.index]?.row : undefined;
    anchor = row && top ? { event: rowEvents(row)[0] ?? row.primary, delta: top.delta } : undefined;
  };
  createEffect(
    on(
      () => props.presentation?.verbosity,
      () => {
        const kept = anchor;
        if (!kept || stick.following()) return;
        const list = items();
        let found = -1;
        for (let i = 0; i < list.length; i++) {
          const row = list[i]!.row;
          if (!row) continue;
          const covered = rowEvents(row);
          if (covered.includes(kept.event)) {
            found = i;
            // A deeper row (an expanded member) is the closer match.
            if (row.events.includes(kept.event)) break;
          } else if (found === -1 && covered.length && covered[0]! > kept.event) {
            found = Math.max(0, i - 1);
            break;
          }
        }
        if (found < 0) return;
        const restore = () => virtual.scrollToIndex(found, { delta: kept.delta });
        restore();
        // Once the new rows are measured, again.
        requestAnimationFrame(restore);
      },
      { defer: true },
    ),
  );

  // Handle scroll events
  const handleScroll = (e: Event) => {
    const target = e.target as HTMLDivElement;
    virtual.update();
    recordAnchor();
    props.onScroll(target.scrollTop, target.scrollHeight, target.clientHeight);
  };

  // Get dimmed card IDs from timeline
  const dimmedCardIds = createMemo(() => props.timeline.dimmedCardIds);

  // Track previous card count for announcements
  let previousCardCount = props.timeline.cards.length;
  let pendingQuestions = new Set<string>();

  // Announce new cards when they appear
  createEffect(() => {
    void props.updateTrigger;
    answerVersion();
    const cards = props.timeline.cards;
    const currentCount = cards.length;

    if (currentCount > previousCardCount) {
      // New card(s) added - announce the latest one
      const newCard = cards[currentCount - 1];
      if (newCard) {
        const summary = getCardSummary(newCard);
        const message = generateNewActivityAnnouncement(newCard.type, summary);
        announce(message);
      }
    }

    const nextPending = new Set<string>();
    for (const card of cards) {
      if (card.type !== 'agent-question') continue;
      const resolved =
        props.questionsResolved || (card.content as Record<string, unknown>)['answered'] === true;
      if (!resolved) nextPending.add(card.id);
      else if (pendingQuestions.has(card.id))
        announce('Agent question resolved; it is no longer awaiting an answer.');
    }
    pendingQuestions = nextPending;
    previousCardCount = currentCount;
  });

  // Auto-scroll to bottom when auto-following and new rows arrive.
  let previousAutoScrollCount = itemCount();
  createEffect(() => {
    void props.updateTrigger;
    const currentCount = itemCount();
    const virtualized = shouldVirtualScroll();
    const added = Math.max(0, currentCount - previousAutoScrollCount);
    previousAutoScrollCount = currentCount;
    // Only while following the bottom, and there are rows.
    if (stick.following() && !props.isAutoFollowPaused && currentCount > 0) {
      // After the DOM has the new row, scroll to the bottom: the feed's own
      // scroll, which never turns following off.
      requestAnimationFrame(() => {
        const behavior: ScrollBehavior =
          prefersReducedMotion() || added > 1 || virtualized ? 'auto' : 'smooth';
        stick.contentChanged(behavior);
        virtual.update();
      });
    }
  });

  // The row menu (`⋯` or right click): "Show hidden events here (N)", expand
  // or collapse, show all (AFP-AREQ2, AFP-AREQ1).
  const [menu, setMenu] = createSignal<{ item: FeedItem; x: number; y: number }>();
  const menuItems = (item: FeedItem): ActivityRowMenuItem[] => {
    const out: ActivityRowMenuItem[] = [];
    const hidden = item.hiddenNext;
    if (hidden) {
      const count = rowEvents(hidden).length;
      const open = expanded().has(hidden.id);
      out.push({
        id: 'hidden',
        label: open
          ? `Hide the hidden events here (${count})`
          : `Show hidden events here (${count})`,
        run: () => toggleIn(setExpanded, hidden.id, !open),
      });
    }
    if (item.row?.members.length) {
      const open = expanded().has(item.key);
      out.push({ id: 'expand', label: open ? 'Collapse' : 'Expand', run: () => toggleRow(item) });
    }
    if (item.row && isClamped(item.row)) {
      const full = showAll().has(item.key);
      out.push({
        id: 'show-all',
        label: full ? 'Shorten' : 'Show all',
        run: () => toggleIn(setShowAll, item.key, !full),
      });
    }
    return out;
  };
  const openMenu = (item: FeedItem, x: number, y: number) => {
    if (menuItems(item).length) setMenu({ item, x, y });
  };

  const renderItem = (item: FeedItem, index: Accessor<number>): JSX.Element => {
    const isFocused = () => focusManager.isFocused(index());
    const row = item.row;
    const card = item.card;
    const isDimmed = () => (card ? dimmedCardIds().has(card.id) : false);
    const ariaLabel = () =>
      card
        ? generateCardAriaLabel(
            card.type === 'thought' && row?.category === 'message' ? 'message' : card.type,
            getCardSummary(card, props.questionsResolved),
            formatTimestamp(card.timestamp),
            index() + 1,
            itemCount(),
          )
        : `${row?.title ?? ''}${row?.detail ? `, ${row.detail}` : ''}, ${index() + 1} of ${itemCount()}`;

    // What the row shows, re-chosen only when its own state changes (a
    // pending question's card is never rebuilt by another row's expansion).
    const mode = createMemo(() => {
      if (row && (row.kind === 'group' || row.kind === 'summary')) return 'group';
      if (row?.kind === 'hidden') return 'hidden';
      if (row?.kind === 'technical') return 'technical';
      // A sub-agent's call, its prompt and its report are one row (AREQ3b).
      if (row?.kind === 'event' && row.category === 'subagent' && row.tool !== undefined)
        return 'subagent';
      // A thought is a one-line stub wherever its level clamps thoughts
      // (AFP-AREQ5, adopted: "thinking as a one-line stub").
      if (
        row?.kind === 'event' &&
        row.category === 'thought' &&
        row.clampLines !== null &&
        !showAll().has(item.key)
      )
        return 'compact';
      if (row && card?.type !== 'agent-question' && isClamped(row) && !showAll().has(item.key))
        return 'compact';
      if (card) return 'card';
      return row ? 'plain' : 'none';
    });
    const body = (): JSX.Element => {
      switch (mode()) {
        case 'group':
          return (
            <ActivityGroupHeader
              row={row!}
              expanded={expanded().has(item.key)}
              reducedMotion={prefersReducedMotion()}
              onToggle={() => toggleRow(item)}
            />
          );
        case 'hidden':
          return (
            <ActivityHiddenMarker
              row={row!}
              expanded={expanded().has(item.key)}
              onToggle={() => toggleRow(item)}
            />
          );
        case 'technical':
          return <ActivityTechnicalRow row={row!} />;
        case 'compact':
          return (
            <ActivityCompactRow
              row={row!}
              reducedMotion={prefersReducedMotion()}
              onShowAll={() => toggleIn(setShowAll, item.key, true)}
            />
          );
        case 'card':
          return untrack(() =>
            renderCardContent(
              card!,
              isDimmed(),
              props.onEventSelect,
              props.onAnswerQuestion ? handleAnswerQuestion : undefined,
              props.onOpenFileLink,
              props.questionsResolved,
              {
                index: item.cardIndex,
                agentName: props.agentName,
                agentModel: props.agentModel,
                message: row?.category === 'message',
                model: row?.model,
                onOpenInRawLlm: props.onOpenInRawLlm,
              },
            ),
          );
        case 'plain':
          return <ActivityPlainRow row={row!} reducedMotion={prefersReducedMotion()} />;
        case 'subagent':
          return (
            <ActivitySubAgentRow
              row={row!}
              reducedMotion={prefersReducedMotion()}
              showAll={showAll().has(item.key)}
              onShowAll={() => toggleIn(setShowAll, item.key, true)}
            />
          );
        default:
          return null;
      }
    };

    const element = (
      <div
        ref={el => virtual.measure(item.key, el)}
        data-row-key={item.key}
        data-row-kind={row?.kind}
        data-card-id={card?.id}
        role="article"
        aria-label={ariaLabel()}
        aria-posinset={index() + 1}
        aria-setsize={itemCount()}
        tabIndex={isFocused() ? 0 : -1}
        onContextMenu={event => {
          if (!props.presentation) return;
          const items = menuItems(item);
          if (!items.length) return;
          event.preventDefault();
          openMenu(item, event.clientX, event.clientY);
        }}
        class={`group/row relative ${prefersReducedMotion() ? '' : 'transition-opacity duration-200'}`}
        classList={{
          'opacity-50': isDimmed(),
          'ring-2 ring-cyan-400/50 ring-offset-2 ring-offset-surface-page rounded-lg': isFocused(),
          'outline outline-2 outline-offset-2 outline-amber-400/80 rounded-lg':
            seekKey() === item.key,
        }}
        style={item.depth ? { 'margin-left': `${item.depth * 1.25}rem` } : undefined}
      >
        {body()}
        <Show when={props.presentation && menuItems(item).length > 0}>
          <button
            type="button"
            class="absolute right-1 top-1 rounded px-1 text-muted opacity-0 hover:text-primary focus:opacity-100 group-hover/row:opacity-100"
            aria-label="Row menu"
            aria-haspopup="menu"
            data-testid="activity-row-menu-button"
            onClick={event => {
              event.stopPropagation();
              const box = (event.currentTarget as HTMLElement).getBoundingClientRect();
              openMenu(item, box.right - 224, box.bottom + 2);
            }}
          >
            ⋯
          </button>
        </Show>
      </div>
    );

    // The hero (the last active card) is wrapped; an item that becomes or
    // stops being the hero is a new item (FeedItem.hero).
    const finalElement = () => {
      if (!item.hero) return element;
      // Build HeroCard props, only adding onStop when defined
      // (exactOptionalPropertyTypes forbids passing undefined)
      const heroProps: import('./HeroCard.js').HeroCardProps = {
        get elapsedMs() {
          return props.heroElapsedMs ?? 0;
        },
        get isRunning() {
          return props.heroIsRunning ?? false;
        },
        children: element,
      };
      if (props.onHeroStop !== undefined) heroProps.onStop = props.onHeroStop;
      return <HeroCard {...heroProps} />;
    };
    return (
      <>
        {/* Branch insertion point before this card (except the first) */}
        <Show when={card && item.depth === 0 && item.cardIndex > 0 && props.onBranch}>
          {(() => {
            // Build props object to handle exactOptionalPropertyTypes:
            // only include `disabled` when branchingDisabled is defined.
            const bipProps: import('./BranchInsertionPoint.js').BranchInsertionPointProps = {
              position: item.cardIndex,
              onBranch: position => {
                const forkPosition = Math.max(0, position - 1);
                props.onBranch?.(position, props.timeline.cards[forkPosition]?.id);
              },
            };
            if (props.branchingDisabled !== undefined) {
              bipProps.disabled = props.branchingDisabled;
            }
            return <BranchInsertionPoint {...bipProps} />;
          })()}
        </Show>
        {untrack(finalElement)}
      </>
    );
  };

  const windowItems = createMemo(() => {
    const { start, end } = virtual.range();
    return items().slice(start, end + 1);
  });

  return (
    <div
      class={`
        relative flex h-full min-w-0 flex-col overflow-hidden
        bg-transparent
        ${props.class ?? ''}
      `}
      classList={{
        'reduce-motion': prefersReducedMotion(),
      }}
      data-testid="activity-timeline"
      data-session-id={props.sessionId ?? ''}
      data-card-count={cardCount()}
      data-connection-state={props.connectionState}
      data-loading={String(props.isLoading)}
    >
      {/* Screen reader live region for announcements */}
      <div
        role="status"
        aria-live={currentPoliteness()}
        aria-atomic="true"
        class="sr-only"
        data-testid="activity-timeline-announcer"
      >
        {currentAnnouncement()}
      </div>

      {/* Connection status badge */}
      <Show when={props.connectionState === 'error' || props.connectionState === 'reconnecting'}>
        <ConnectionStatusBadge state={props.connectionState} />
      </Show>

      {/* Loading overlay */}
      <Show when={props.isLoading && isTimelineEmpty()}>
        <LoadingIndicator />
      </Show>

      {/* Error display */}
      <Show when={props.error}>
        <div
          class="p-4 bg-red-900/20 border-b border-red-800 text-status-error text-sm"
          role="alert"
        >
          <span class="font-semibold">Error:</span> {props.error?.message}
        </div>
      </Show>

      {/* Timeline content with feed pattern */}
      <div
        ref={setScrollContainerRef}
        role="feed"
        aria-busy={props.isLoading}
        aria-label="Agent activity timeline"
        tabIndex={0}
        class={`
          min-w-0 flex-1 overflow-y-auto overflow-x-hidden py-2
          focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400/50 focus-visible:ring-inset
        `}
        classList={{
          'transition-none': prefersReducedMotion(),
        }}
        onScroll={handleScroll}
        onKeyDown={handleKeyDown}
        data-testid="activity-timeline-scroll-container"
      >
        {leading}
        {/* Empty state */}
        <Show when={isTimelineEmpty() && !props.isLoading}>
          <div
            class="flex items-center justify-center h-full text-muted"
            role="status"
            aria-label="Waiting for agent activity"
          >
            <div class="text-center">
              <div class="text-4xl mb-2" aria-hidden="true">
                <span role="img" aria-label="Robot">
                  &#x1F916;
                </span>
              </div>
              <div class="text-sm">Waiting for agent activity...</div>
            </div>
          </div>
        </Show>

        {/* The rows: in a virtual list (TDP-AREQ25, AFP): only the rows near the
            viewport are in the DOM, between two spacers. */}
        <div
          ref={setListRef}
          data-testid="activity-feed-rows"
          data-row-count={itemCount()}
          data-seek-row={seekKey()}
          data-window={`${virtual.range().start}-${virtual.range().end}`}
        >
          <div style={{ height: `${virtual.topPad()}px` }} aria-hidden="true" />
          <For each={windowItems()}>
            {item => renderItem(item, () => itemIndex().get(item) ?? -1)}
          </For>
          <div style={{ height: `${virtual.bottomPad()}px` }} aria-hidden="true" />
        </div>

        {/* Fork point indicator */}
        <Show when={props.timeline.hasFork}>
          <div
            class="relative py-2"
            role="separator"
            aria-label="Fork point - events after this point are from a different timeline"
          >
            <div class="absolute inset-0 flex items-center" aria-hidden="true">
              <div class="w-full border-t border-dashed border-cyan-400/50" />
            </div>
            <div class="relative flex justify-center">
              <span class="bg-surface-overlay px-3 text-xs text-brand-primary font-medium">
                Fork Point
              </span>
            </div>
          </div>
        </Show>
      </div>

      <Present when={menu()}>
        {open => (
          <ActivityRowMenu
            x={open().x}
            y={open().y}
            items={menuItems(open().item)}
            onClose={() => setMenu(undefined)}
          />
        )}
      </Present>

      {/* Jump to latest (shown while auto-follow is off): the only sign that
          the feed is not following (the operator, 2026-11-19: "The button is
          enough to signify that auto-follow is not enabled"); a click
          resumes following. Opaque, on the popup surface, so text behind it
          never shows through. Shows the unseen event count. */}
      <Show when={props.isAutoFollowPaused && !isTimelineEmpty()}>
        <button
          onClick={props.onJumpToLatest}
          class={`
            absolute bottom-3 right-3 z-10
            flex h-8 min-w-8 items-center justify-center gap-1
            px-2 rounded-full popup-surface shadow-md
            border border-cyan-400/60
            text-brand-primary text-xs font-medium
            hover:border-cyan-400
            focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
            ${prefersReducedMotion() ? '' : 'transition-all duration-200'}
          `}
          aria-label={
            props.unseenEventCount > 0
              ? `Jump to latest activity (${props.unseenEventCount} new event${props.unseenEventCount === 1 ? '' : 's'})`
              : 'Jump to latest activity'
          }
          title={
            props.unseenEventCount > 0
              ? `Jump to latest (${props.unseenEventCount} new)`
              : 'Jump to latest'
          }
          data-testid="jump-to-latest-button"
        >
          {/* Small, in the corner (the operator, 2026-11-23: "The Jump to
              latest button is currently too long and obscrures too much of
              the content"): the arrow and the unseen count; the words are
              its tooltip and accessible name. */}
          <span aria-hidden="true">&#8595;</span>
          <Show when={props.unseenEventCount > 0}>
            <span
              class="
                inline-flex items-center justify-center
                min-w-[1.125rem] h-[1.125rem] px-1 rounded-full
                bg-cyan-400 text-surface-page text-[0.6875rem] font-bold
              "
              data-testid="unseen-event-count"
            >
              {props.unseenEventCount}
            </span>
          </Show>
        </button>
      </Show>
    </div>
  );
}

// =============================================================================
// Connected Component
// =============================================================================

/**
 * Connected ActivityTimeline component.
 *
 * This component integrates with SSE events via the useActivityTimeline hook
 * and manages the timeline ViewModel state.
 */
export function ActivityTimeline(props: ActivityTimelineProps): JSX.Element {
  // Use the SSE hook to get timeline data
  const { timeline, isLoading, error, connectionState, updateTrigger } = useActivityTimeline(
    () => props.sessionId,
    {
      initialEvents: () => {
        const configured = props.initialEvents;
        return typeof configured === 'function' ? configured() : (configured ?? []);
      },
      initialEventsOwnerSessionId: () => {
        const configured = props.initialEventsOwnerSessionId;
        return typeof configured === 'function' ? configured() : configured;
      },
      autoSubscribe: true,
      subscribeToSessionEvents: props.subscribeToSessionEvents,
      onError: err => {
        console.error('[ActivityTimeline] SSE error:', err);
      },
      onConnectionStateChange: state => {
        console.log('[ActivityTimeline] Connection state:', state);
      },
    },
  );

  // Track auto-follow pause state
  const [isAutoFollowPaused, setIsAutoFollowPaused] = createSignal(false);

  // Track the number of new events that arrived while auto-follow was paused.
  // This counter resets when the user jumps to latest or auto-follow resumes.
  const [unseenEventCount, setUnseenEventCount] = createSignal(0);

  // Track card count so we can detect new arrivals while paused
  let lastKnownCardCount = 0;

  // Update pause state when auto-follow changes in the VM, and track unseen events
  createEffect(() => {
    // Access trigger to establish dependency
    updateTrigger();
    const vm = timeline();
    const paused = !vm.isAutoFollowing;
    const currentCardCount = vm.cardCount;

    if (paused && currentCardCount > lastKnownCardCount && lastKnownCardCount > 0) {
      // New cards arrived while paused -- increment unseen count
      setUnseenEventCount(prev => prev + (currentCardCount - lastKnownCardCount));
    }

    if (!paused) {
      // Auto-follow just resumed -- clear unseen count
      setUnseenEventCount(0);
    }

    lastKnownCardCount = currentCardCount;
    setIsAutoFollowPaused(paused);
  });

  // ---------------------------------------------------------------------------
  // Hero card state (M7)
  // ---------------------------------------------------------------------------

  const [heroElapsedMs, setHeroElapsedMs] = createSignal(0);
  const [heroCardId, setHeroCardId] = createSignal<string | null>(null);

  const heroVM = new HeroCardVM({
    onStop: cardId => {
      console.log('[ActivityTimeline] Stop requested for card:', cardId);
      props.onHeroStop?.();
    },
  });

  const handleHeroStop = () => {
    if (heroVM.canStop) {
      heroVM.stop();
      return;
    }
    props.onHeroStop?.();
  };

  // Tick the hero timer every second while active
  const heroInterval = setInterval(() => {
    if (heroVM.state === 'active') {
      heroVM.tick(Date.now());
      setHeroElapsedMs(heroVM.elapsedMs);
    }
  }, 1000);
  onCleanup(() => clearInterval(heroInterval));

  // Track the hero card (last card when connected/loading)
  createEffect(() => {
    updateTrigger(); // reactive dependency on SSE updates
    const vm = timeline();
    const cards = vm.cards;
    const state = connectionState();

    // The last card is the hero when the session is actively connected
    const isActive = state === 'connected' || state === 'connecting';

    if (isActive && cards.length > 0) {
      const lastCard = cards[cards.length - 1]!;
      if (lastCard.id !== heroCardId()) {
        // New hero card
        heroVM.setCard(lastCard.id, lastCard.type, lastCard.timestamp.getTime());
        setHeroCardId(lastCard.id);
        setHeroElapsedMs(heroVM.elapsedMs);
      }
    } else if (!isActive && heroCardId() !== null) {
      // Session is no longer active, complete the hero
      heroVM.complete();
      setHeroElapsedMs(heroVM.elapsedMs);
      // Don't clear heroCardId - keep showing the completed hero
    }
  });

  // Scroll position updates: recorded only; following is the view's
  // (createStickToBottom), reported through handleFollowChange.
  const handleScroll = (scrollTop: number, scrollHeight: number, clientHeight: number) => {
    timeline().recordScrollPosition(scrollTop, scrollHeight - clientHeight);
  };
  const handleFollowChange = (following: boolean) => {
    const vm = timeline();
    if (following) vm.enableAutoFollow();
    else vm.disableAutoFollow();
    setIsAutoFollowPaused(!following);
    if (following) setUnseenEventCount(0);
  };

  // Handle jump to latest
  const handleJumpToLatest = () => {
    const vm = timeline();
    vm.enableAutoFollow();
    setIsAutoFollowPaused(false);
    setUnseenEventCount(0);

    // Scroll to bottom.
    // Guard against environments where scrollTo is not available (e.g., jsdom in tests).
    const container = document.querySelector('[data-testid="activity-timeline-scroll-container"]');
    if (container) {
      if (typeof container.scrollTo === 'function') {
        container.scrollTo({
          top: container.scrollHeight,
          behavior: 'smooth',
        });
      } else {
        container.scrollTop = container.scrollHeight;
      }
    }
  };

  // Handle event selection
  const handleEventSelect = (eventId: string) => {
    const vm = timeline();
    vm.selectCard(eventId);
    props.onEventSelect?.(eventId);
  };

  // Handle branch insertion point click (M8).
  // Sets a fork position in the timeline VM, which triggers dimming of
  // all cards after the fork point through the dimmedCardIds getter.
  const handleBranch = (position: number) => {
    const vm = timeline();
    const forkPosition = Math.max(0, position - 1);
    vm.setForkPosition(forkPosition);
    props.onBranch?.(position, vm.cards[forkPosition]?.id);
  };

  // ---------------------------------------------------------------------------
  // Timeline search (M11)
  // ---------------------------------------------------------------------------

  const [isSearchOpen, setIsSearchOpen] = createSignal(false);
  const [searchMatchCount, setSearchMatchCount] = createSignal(0);
  const [searchCurrentMatch, setSearchCurrentMatch] = createSignal(0);
  const [searchError, setSearchError] = createSignal<string | null>(null);

  const searchVM = new TimelineSearchVM({
    getCardContent: (cardId: string) => {
      const vm = timeline();
      const card = vm.cards.find(c => c.id === cardId);
      if (!card) return '';
      // Extract text content from card for searching
      const content = card.content as Record<string, unknown>;
      switch (card.type) {
        case 'thought':
          return (content['text'] as string) ?? '';
        case 'ran':
          return `${(content['command'] as string) ?? ''} ${(content['output'] as string) ?? ''}`;
        case 'edited':
        case 'read':
        case 'deleted': {
          const files = (content['files'] as Array<{ path: string }>) ?? [];
          return files.map(f => f.path).join(' ');
        }
        case 'user':
          return (content['message'] as string) ?? '';
        case 'completed':
          return (content['summary'] as string) ?? '';
        case 'plan': {
          const entries = (content['entries'] as Array<{ content: string }>) ?? [];
          return entries.map(e => e.content).join(' ');
        }
        case 'llm-request': {
          const model = (content['model'] as string) ?? '';
          const summary = (content['responseSummary'] as string) ?? '';
          return `${model} ${summary}`;
        }
        case 'sub-agent': {
          const subAgentId = (content['subAgentId'] as string) ?? '';
          const latestActivity = (content['latestActivity'] as string) ?? '';
          return `${subAgentId} ${latestActivity}`;
        }
        default:
          return JSON.stringify(content);
      }
    },
    onMatchChange: () => {
      setSearchMatchCount(searchVM.matchCount);
      setSearchCurrentMatch(searchVM.currentMatchIndex + 1); // 1-based for display
    },
    onMatchesChange: () => {
      setSearchMatchCount(searchVM.matchCount);
      setSearchCurrentMatch(searchVM.currentMatchIndex + 1);
    },
  });

  // Ctrl+F keyboard handler for search activation
  const handleGlobalKeyDown = (e: KeyboardEvent) => {
    if ((e.ctrlKey || e.metaKey) && e.key === 'f') {
      e.preventDefault();
      if (!isSearchOpen()) {
        // Provide card IDs to the search VM
        const vm = timeline();
        searchVM.setCardIds(vm.cards.map(c => c.id));
        searchVM.activate(0);
        setIsSearchOpen(true);
      }
    }
  };

  if (typeof window !== 'undefined') {
    window.addEventListener('keydown', handleGlobalKeyDown);
    onCleanup(() => window.removeEventListener('keydown', handleGlobalKeyDown));
  }

  // Close search overlay and reset state
  const handleSearchClose = () => {
    searchVM.cancel();
    setIsSearchOpen(false);
    setSearchMatchCount(0);
    setSearchCurrentMatch(0);
    setSearchError(null);
  };

  // Handle search query / option changes from the overlay
  const handleSearch = (
    query: string,
    options: { caseSensitive: boolean; wholeWord: boolean; regex: boolean },
  ) => {
    searchVM.setQuery(query);
    // Map overlay's `regex` option to VM's `useRegex`
    searchVM.setOptions({
      caseSensitive: options.caseSensitive,
      wholeWord: options.wholeWord,
      useRegex: options.regex,
    });
    // Update card IDs in case new cards arrived
    const vm = timeline();
    searchVM.setCardIds(vm.cards.map(c => c.id));
    searchVM.performSearch();
    setSearchMatchCount(searchVM.matchCount);
    setSearchCurrentMatch(searchVM.currentMatchIndex >= 0 ? searchVM.currentMatchIndex + 1 : 0);
    setSearchError(searchVM.lastSearchError);
  };

  const classValue = props.class;

  return (
    <div class="flex flex-col h-full">
      <div class="flex-1 min-h-0">
        <ActivityTimelineView
          agentName={props.agentName}
          agentModel={props.agentModel}
          sessionId={props.sessionId}
          leading={props.leading}
          timeline={timeline()}
          // A stopped or interrupted (dormant) session's question stays
          // answerable: answering resumes it (Agent-Question-Automation,
          // inbox-on-stop).
          questionsResolved={
            isTerminalStatus(props.sessionStatus ?? '') &&
            props.sessionStatus !== 'stopped' &&
            props.sessionStatus !== 'interrupted'
          }
          updateTrigger={updateTrigger()}
          isLoading={isLoading()}
          connectionState={connectionState()}
          error={error()}
          isAutoFollowPaused={isAutoFollowPaused()}
          unseenEventCount={unseenEventCount()}
          onEventSelect={handleEventSelect}
          onJumpToLatest={handleJumpToLatest}
          onScroll={handleScroll}
          onFollowChange={handleFollowChange}
          onBranch={handleBranch}
          {...(props.onAnswerQuestion !== undefined
            ? { onAnswerQuestion: props.onAnswerQuestion }
            : {})}
          {...(props.onOpenFileLink !== undefined ? { onOpenFileLink: props.onOpenFileLink } : {})}
          {...(props.onOpenInRawLlm !== undefined ? { onOpenInRawLlm: props.onOpenInRawLlm } : {})}
          {...(classValue !== undefined ? { class: classValue } : {})}
          {...(props.enableVirtualScroll !== undefined
            ? { enableVirtualScroll: props.enableVirtualScroll }
            : {})}
          {...(props.virtualScrollThreshold !== undefined
            ? { virtualScrollThreshold: props.virtualScrollThreshold }
            : {})}
          {...(props.focusTimestampMs !== undefined
            ? { focusTimestampMs: props.focusTimestampMs }
            : {})}
          {...(heroCardId() !== null
            ? {
                heroCardId: heroCardId(),
                heroElapsedMs: heroElapsedMs(),
                heroIsRunning: heroVM.state === 'active',
                onHeroStop: handleHeroStop,
              }
            : {})}
        />
      </div>
      <TimelineSearchOverlay
        isOpen={isSearchOpen()}
        onClose={handleSearchClose}
        onSearch={handleSearch}
        onNext={() => {
          searchVM.nextMatch();
          setSearchCurrentMatch(searchVM.currentMatchIndex + 1);
        }}
        onPrevious={() => {
          searchVM.previousMatch();
          setSearchCurrentMatch(searchVM.currentMatchIndex + 1);
        }}
        matchCount={searchMatchCount()}
        currentMatch={searchCurrentMatch()}
        error={searchError()}
      />
    </div>
  );
}

// =============================================================================
// Sub-components
// =============================================================================

/**
 * Connection status badge component.
 */
function ConnectionStatusBadge(props: { state: SSEConnectionState }): JSX.Element {
  const stateStyles: Record<SSEConnectionState, { bg: string; text: string }> = {
    disconnected: { bg: 'bg-surface-hover', text: 'text-primary' },
    connecting: { bg: 'bg-yellow-900/50', text: 'text-yellow-400' },
    connected: { bg: 'bg-green-900/50', text: 'text-green-400' },
    reconnecting: { bg: 'bg-orange-900/50', text: 'text-orange-400' },
    error: { bg: 'bg-red-900/50', text: 'text-red-400' },
  };

  const stateLabels: Record<SSEConnectionState, string> = {
    disconnected: 'Disconnected',
    connecting: 'Connecting...',
    connected: 'Connected',
    reconnecting: 'Reconnecting...',
    error: 'Connection Error',
  };

  const style = stateStyles[props.state];

  return (
    <div
      class={`
        absolute right-2 top-2 z-10
        flex items-center gap-1.5
        px-2 py-1 rounded
        text-xs font-medium
        ${style.bg} ${style.text}
      `}
      role="status"
      aria-live="polite"
      data-testid="connection-status-badge"
    >
      <span
        class={`
          h-1.5 w-1.5 rounded-full
          ${
            props.state === 'connected'
              ? 'bg-green-400'
              : props.state === 'error'
                ? 'bg-red-400'
                : props.state === 'reconnecting'
                  ? 'bg-orange-400 animate-pulse'
                  : 'bg-gray-400'
          }
        `}
        aria-hidden="true"
      />
      {stateLabels[props.state]}
    </div>
  );
}

/**
 * Loading indicator component.
 */
function LoadingIndicator(): JSX.Element {
  return (
    <div
      class="absolute inset-0 z-10 flex items-center justify-center bg-surface-page/80"
      role="status"
      aria-label="Loading activity timeline"
      data-testid="loading-indicator"
    >
      <div class="flex flex-col items-center gap-3">
        <div
          class="h-8 w-8 animate-spin rounded-full border-2 border-cyan-400 border-t-transparent"
          aria-hidden="true"
        />
        <span class="text-sm text-secondary">Loading activity...</span>
      </div>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default ActivityTimeline;
