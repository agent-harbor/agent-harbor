/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The production cards the activity feed draws for the rows it does not draw
 * itself (activity-feed-gui.md FST-B-54): an open agent question, a plan, a
 * sub-agent's or a delegation's events. One card per card type of the
 * session's activity view model.
 */

import type { JSX } from 'solid-js';

import { modelDisplayName, modelLabel } from '../../../lib/model-display-name.js';

import type {
  AgentQuestionAnswer,
  SessionAgentQuestionKind,
  SessionAgentQuestionOption,
} from '../../../api.js';
import type { ActivityCard as ActivityCardType } from '../../../viewmodel/activity-timeline-vm.js';
import type { LinkSpan } from '../../../lib/hit-test.js';
import { ActivityCard } from '../ActivityCard.js';
import type { OpenFileLinkHandler } from '../LinkifiedText.js';
import { ThoughtCard } from './ThoughtCard.js';
import { RanCard } from './RanCard.js';
import { EditedCard } from './EditedCard.js';
import { ReadCard } from './ReadCard.js';
import { DeletedCard } from './DeletedCard.js';
import { UserCard } from './UserCard.js';
import { TaskCompletedCard } from './TaskCompletedCard.js';
import { PlanCard, type PlanEntry, type PlanEntryPriority } from './PlanCard.js';
import { LlmRequestCard } from './LlmRequestCard.js';
import { AgentQuestionCard } from './AgentQuestionCard.js';
import {
  DelegationActivityCard,
  displayOrchestrationKind,
  OrchestrationActivityCard,
  SubAgentActivityCard,
} from '../HarnessActivityCards.js';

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
export function getCardSummary(card: ActivityCardType, questionsResolved = false): string {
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
export function renderCardContent(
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
    /** The LLM-request card's "Open in LLM". */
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
      const thoughtProps: import('./ThoughtCard.js').ThoughtCardProps = {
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
      const ranProps: import('./RanCard.js').RanCardProps = {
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
      const userProps: import('./UserCard.js').UserCardProps = {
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

      const planProps: import('./PlanCard.js').PlanCardProps = {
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

      const llmProps: import('./LlmRequestCard.js').LlmRequestCardProps = {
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

      const subAgentProps: import('../HarnessActivityCards.js').SubAgentActivityCardProps = {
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
      const delegationProps: import('../HarnessActivityCards.js').DelegationActivityCardProps = {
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
      const orchestrationProps: import('../HarnessActivityCards.js').OrchestrationActivityCardProps =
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

      const questionProps: import('./AgentQuestionCard.js').AgentQuestionCardProps = {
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
